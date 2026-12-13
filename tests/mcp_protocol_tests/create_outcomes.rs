//! T02: dedup results keep the Memory wire shape and publish only their own effects.

use super::{call_tool_json, create_via_mcp, embedding_coherence, scalar_count, TestHandler};
use engram::realtime::{EventType, RealtimeManager};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

const ORIGINAL: &str = "alpha beta gamma delta epsilon";
const VARIANT: &str = "alpha beta gamma delta epsilon zeta";
const WORKSPACE: &str = "t02";

fn request(content: &str) -> Value {
    json!({"content": content, "memory_type": "note", "workspace": WORKSPACE})
}

fn memory_id(result: &Value) -> i64 {
    result["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("expected Memory: {result}"))
}

fn tags(memory: &Value) -> Vec<&str> {
    let mut tags: Vec<_> = memory["tags"]
        .as_array()
        .expect("memory tags")
        .iter()
        .map(|tag| tag.as_str().expect("tag is a string"))
        .collect();
    tags.sort_unstable();
    tags
}

fn same_memory_shape(original: &Value, result: &Value) {
    assert_eq!(
        original
            .as_object()
            .expect("original Memory object")
            .keys()
            .collect::<Vec<_>>(),
        result
            .as_object()
            .expect("deduplicated Memory object")
            .keys()
            .collect::<Vec<_>>()
    );
}

fn realtime_handler() -> (TestHandler, RealtimeManager) {
    let mut handler = TestHandler::new();
    let realtime = RealtimeManager::new();
    handler.ctx.realtime = Some(realtime.clone());
    (handler, realtime)
}

fn search_args() -> Value {
    json!({"query": ORIGINAL, "workspace": WORKSPACE, "strategy": "keyword", "rerank": false})
}

fn search(handler: &TestHandler, params: &Value) -> Value {
    call_tool_json(handler, 2001, "memory_search", params.clone())
}

fn warm_search(handler: &TestHandler, params: &Value) -> Value {
    let results = search(handler, params);
    assert_search_hit(handler, params, &results);
    results
}

fn assert_search_hit(handler: &TestHandler, params: &Value, expected: &Value) {
    let hits = handler.ctx.search_cache.stats().exact_hits;
    assert_eq!(search(handler, params), *expected);
    assert_eq!(
        handler.ctx.search_cache.stats().exact_hits,
        hits + 1,
        "expected a cache hit for {params}"
    );
}

fn audit_events(handler: &TestHandler, event_type: &str) -> i64 {
    handler
        .storage
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM enrichment_events WHERE event_type = ?",
                [event_type],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

fn assert_merge_changes(
    handler: &TestHandler,
    realtime: &RealtimeManager,
    id: i64,
    expected: &[&str],
) {
    let params: String = handler
        .storage
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT params FROM enrichment_events
                 WHERE memory_id = ? AND event_type = 'memory_updated'
                 ORDER BY id DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )?)
        })
        .expect("latest memory_updated audit receipt");
    let params: Value = serde_json::from_str(&params).expect("valid audit params JSON");
    let events = realtime.get_events_after(0);
    let last = events.last().expect("latest realtime event");
    assert_eq!(last.event_type, EventType::MemoryUpdated);
    assert_eq!(last.workspace(), Some(WORKSPACE));
    assert_eq!(last.memory_id, Some(id));
    assert_eq!(
        last.changes
            .as_ref()
            .map(|fields| fields.iter().map(String::as_str).collect::<Vec<_>>()),
        Some(expected.to_vec()),
        "realtime changes"
    );
    assert_eq!(params["fields_changed"], json!(expected), "audit changes");
}

#[test]
fn t02_exact_skip_is_read_only_even_with_a_completed_or_pending_job() {
    let (handler, realtime) = realtime_handler();
    let created = create_via_mcp(&handler, 2010, request(ORIGINAL));
    let id = memory_id(&created);
    let warm = warm_search(&handler, &search_args());

    let mut skip = request("  ALPHA beta gamma delta epsilon  ");
    skip["dedup_mode"] = json!("skip");
    skip["defer_embedding"] = json!(true);
    let result = create_via_mcp(&handler, 2011, skip);

    same_memory_shape(&created, &result);
    assert_eq!(memory_id(&result), id);
    assert_eq!(result["content"], ORIGINAL);
    assert_eq!(result["version"], 1);
    assert_eq!(
        embedding_coherence(&handler, id),
        (1, 1, Some("complete".into()))
    );
    assert_eq!(
        scalar_count(&handler, "SELECT COUNT(*) FROM memory_versions"),
        1
    );
    assert_eq!(
        scalar_count(&handler, "SELECT COUNT(*) FROM memory_events"),
        1
    );
    assert_eq!(
        audit_events(&handler, "memory_created"),
        1,
        "Skip did not create another memory"
    );
    let events = realtime.get_events_after(0);
    assert_eq!(
        events.len(),
        1,
        "Skip must emit no realtime event: {events:?}"
    );
    assert_eq!(events[0].event_type, EventType::MemoryCreated);
    assert_search_hit(&handler, &search_args(), &warm);

    let mut deferred = request("still waiting for its embedding worker");
    deferred["defer_embedding"] = json!(true);
    let pending_id = memory_id(&create_via_mcp(&handler, 2013, deferred.clone()));
    deferred["dedup_mode"] = json!("skip");
    deferred["defer_embedding"] = json!(false);
    assert_eq!(
        memory_id(&create_via_mcp(&handler, 2014, deferred)),
        pending_id
    );
    assert_eq!(
        embedding_coherence(&handler, pending_id),
        (0, 0, Some("pending".into()))
    );
}

#[test]
fn t02_exact_merge_publishes_update_and_refreshes_warm_search() {
    merge_publishes_update_and_refreshes_warm_search(false);
}

#[test]
fn t02_semantic_merge_publishes_update_and_refreshes_warm_search() {
    merge_publishes_update_and_refreshes_warm_search(true);
}

fn merge_publishes_update_and_refreshes_warm_search(semantic: bool) {
    let (handler, realtime) = realtime_handler();
    let mut first = request(ORIGINAL);
    first["tags"] = json!(["original"]);
    first["metadata"] = json!({"keep": {"nested": true}, "replace": "old"});
    let created = create_via_mcp(&handler, 2020, first);
    let id = memory_id(&created);
    assert_eq!(
        warm_search(&handler, &search_args())[0]["memory"]["tags"],
        json!(["original"])
    );
    // This second hot result does not contain the target at all: invalidating
    // only cached rows containing its id would miss its new tag membership.
    let mut by_new_tag = search_args();
    by_new_tag["tags"] = json!(["merged"]);
    assert_eq!(warm_search(&handler, &by_new_tag), json!([]));

    let mut merge = request(if semantic { VARIANT } else { ORIGINAL });
    merge["dedup_mode"] = json!("merge");
    if semantic {
        merge["dedup_threshold"] = json!(0.5);
    }
    merge["tags"] = json!(["original", "merged"]);
    merge["metadata"] = json!({"add": 7, "replace": "new"});
    merge["ttl_seconds"] = json!(0); // The permanent memory already has no expiry.
    merge["defer_embedding"] = json!(true);
    let merged = create_via_mcp(&handler, 2021, merge);

    same_memory_shape(&created, &merged);
    assert_eq!(memory_id(&merged), id, "semantic={semantic}");
    assert_eq!(merged["workspace"], WORKSPACE);
    assert_eq!(merged["scope"], created["scope"]);
    assert_eq!(merged["content"], ORIGINAL);
    assert_eq!(merged["version"], 2);
    assert_eq!(
        merged["metadata"],
        json!({"keep": {"nested": true}, "add": 7, "replace": "new"})
    );
    let expected_tags = ["merged", "original"];
    assert_eq!(tags(&merged), expected_tags);
    assert_eq!(
        embedding_coherence(&handler, id),
        (1, 1, Some("complete".into()))
    );
    assert_eq!(handler.ctx.hnsw_index.read().len(), 1);
    assert_eq!(
        scalar_count(&handler, "SELECT COUNT(*) FROM memory_versions"),
        2
    );
    assert_eq!(
        scalar_count(
            &handler,
            "SELECT COUNT(*) FROM memory_events WHERE event_type = 'updated'"
        ),
        1
    );
    let refreshed = search(&handler, &search_args());
    assert_eq!(
        tags(&refreshed[0]["memory"]),
        expected_tags,
        "semantic={semantic}: {refreshed}"
    );
    assert_eq!(search(&handler, &by_new_tag)[0]["memory"]["id"], id);
    assert_eq!(audit_events(&handler, "memory_created"), 1);
    assert_eq!(audit_events(&handler, "memory_updated"), 1);
    let events = realtime.get_events_after(0);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_merge_changes(&handler, &realtime, id, &["tags", "metadata"]);
}

#[test]
fn t02_merge_events_report_only_actual_value_changes() {
    let (handler, realtime) = realtime_handler();
    let mut input = request(ORIGINAL);
    input["tags"] = json!(["first", "second"]);
    input["metadata"] = json!({"same": {"value": 1}});
    input["importance"] = json!(0.25);
    input["media_url"] = json!("local:///original.png");
    input["tier"] = json!("daily");
    input["ttl_seconds"] = json!(3600);
    let created = create_via_mcp(&handler, 2023, input.clone());
    let id = memory_id(&created);

    input["dedup_mode"] = json!("merge");
    input["tags"] = json!(["second", "first", "first"]);
    input.as_object_mut().unwrap().remove("ttl_seconds");
    let unchanged = create_via_mcp(&handler, 2024, input.clone());
    assert_eq!(memory_id(&unchanged), id);
    assert_eq!(unchanged["version"], 2, "Merge still versions a no-op");
    assert_eq!(unchanged["expires_at"], created["expires_at"]);
    assert_merge_changes(&handler, &realtime, id, &[]);

    input["importance"] = json!(0.75);
    input["media_url"] = json!("local:///updated.png");
    input["ttl_seconds"] = json!(7200);
    let changed = create_via_mcp(&handler, 2025, input);
    assert_eq!(memory_id(&changed), id);
    assert_eq!(changed["version"], 3);
    assert_eq!(changed["importance"], 0.75);
    assert_eq!(changed["media_url"], "local:///updated.png");
    assert_ne!(changed["expires_at"], unchanged["expires_at"]);
    assert_merge_changes(&handler, &realtime, id, &["importance", "ttl", "media_url"]);
    assert_eq!(audit_events(&handler, "memory_updated"), 2);
    assert_eq!(realtime.get_events_after(0).len(), 3);
}

#[test]
fn t02_reject_and_allow_keep_their_wire_contract_and_scope_isolation() {
    let (handler, realtime) = realtime_handler();
    let mut first = request(ORIGINAL);
    first["scope"] = json!({"user": {"user_id": "one"}});
    let created = create_via_mcp(&handler, 2030, first.clone());
    let id = memory_id(&created);

    let mut reject = first.clone();
    reject["dedup_mode"] = json!("reject");
    let exact = create_via_mcp(&handler, 2031, reject.clone());
    assert!(
        exact["error"]
            .as_str()
            .is_some_and(|e| e.contains(&format!("id={id}"))),
        "{exact}"
    );
    reject["content"] = json!(VARIANT);
    reject["dedup_threshold"] = json!(0.5);
    let semantic = create_via_mcp(&handler, 2032, reject.clone());
    assert_eq!(semantic["error"]["code"], "conflict", "{semantic}");
    assert_eq!(
        semantic["error"]["details"]["existing_id"], id,
        "{semantic}"
    );
    assert_eq!(audit_events(&handler, "memory_created"), 1);
    assert_eq!(realtime.get_events_after(0).len(), 1);

    reject["scope"] = json!({"user": {"user_id": "two"}});
    reject["dedup_mode"] = json!("merge");
    let different_scope = create_via_mcp(&handler, 2033, reject.clone());
    assert_ne!(memory_id(&different_scope), id);
    assert_eq!(different_scope["scope"], reject["scope"]);
    reject["workspace"] = json!("t02-other");
    reject["scope"] = first["scope"].clone();
    let different_workspace = create_via_mcp(&handler, 2034, reject);
    assert_ne!(memory_id(&different_workspace), id);
    assert_eq!(different_workspace["workspace"], "t02-other");

    first["dedup_mode"] = json!("allow");
    first["dedup_threshold"] = json!(0.5);
    let allowed = create_via_mcp(&handler, 2035, first);
    same_memory_shape(&created, &allowed);
    assert_ne!(memory_id(&allowed), id);
    assert_eq!(allowed["scope"], created["scope"]);
    assert_eq!(scalar_count(&handler, "SELECT COUNT(*) FROM memories"), 4);
    assert_eq!(audit_events(&handler, "memory_created"), 4);
}

const WRITER_DEADLINE: Duration = Duration::from_secs(5);

thread_local! {
    // rusqlite's callback accepts a plain fn, so give only writer B a gate via TLS.
    static WRITER_GATE: RefCell<Option<(Sender<()>, Receiver<()>)>> = const { RefCell::new(None) };
}

fn wait_for_first_writer(attempt: i32) -> bool {
    attempt == 0
        && WRITER_GATE.with(|gate| {
            gate.borrow_mut()
                .take()
                .is_some_and(|(blocked, committed)| {
                    blocked.send(()).is_ok() && committed.recv_timeout(WRITER_DEADLINE).is_ok()
                })
        })
}

#[test]
fn t02_semantic_merge_preserves_concurrent_writer_fields() {
    semantic_merge_after_a_concurrent_writer_commits(PeerChange::Metadata);
}

#[test]
fn t02_semantic_merge_conflicts_if_the_concurrent_writer_changes_the_target() {
    semantic_merge_after_a_concurrent_writer_commits(PeerChange::Content);
}

#[test]
fn t02_semantic_merge_conflicts_on_model_swap_before_lock() {
    semantic_merge_after_a_concurrent_writer_commits(PeerChange::Model);
}

#[test]
fn t02_semantic_dedup_ignores_other_model_even_with_identical_vector() {
    for mode in ["merge", "skip", "reject"] {
        let handler = TestHandler::new();
        let id = memory_id(&create_via_mcp(&handler, 2043, request(ORIGINAL)));
        assert_eq!(
            handler
                .storage
                .connection()
                .execute(
                    "UPDATE embeddings SET model='other-space' WHERE memory_id=?",
                    [id]
                )
                .unwrap(),
            1
        );
        let mut input = request(VARIANT);
        input["dedup_mode"] = json!(mode);
        input["dedup_threshold"] = json!(0.5);
        input["tags"] = json!(["new"]);
        let created = create_via_mcp(&handler, 2044, input);
        assert_ne!(memory_id(&created), id, "{mode}: {created}");
        assert_eq!(scalar_count(&handler, "SELECT COUNT(*) FROM memories"), 2);
        assert_eq!(audit_events(&handler, "memory_updated"), 0);
    }
}

#[derive(Clone, Copy)]
enum PeerChange {
    Metadata,
    Content,
    Model,
}

fn semantic_merge_after_a_concurrent_writer_commits(change: PeerChange) {
    let changed_content = matches!(change, PeerChange::Content);
    use engram::storage::{queries::update_memory, Storage};
    use engram::types::{StorageConfig, UpdateMemoryInput};

    let dir = tempfile::tempdir().expect("database directory");
    let db_path = dir.path().canonicalize().unwrap().join("writers.db");
    let config: StorageConfig =
        serde_json::from_value(json!({"db_path": db_path, "auto_sync": false})).unwrap();
    let a = TestHandler::with_storage(
        Storage::open(config.clone()).expect("writer A connection"),
        super::create_embedder(&super::EmbeddingConfig::default()).unwrap(),
    );
    let b = TestHandler::with_storage(
        Storage::open(config.clone()).expect("writer B connection"),
        a.ctx.embedder.clone(),
    );
    let mut original = request(ORIGINAL);
    original["tags"] = json!(["original"]);
    original["metadata"] = json!({"original": true});
    let id = memory_id(&create_via_mcp(&a, 2040, original));

    let result = std::thread::scope(|scope| {
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let (committed_tx, committed_rx) = mpsc::channel();
        let transaction = a.storage.with_transaction(|conn| {
            let update: UpdateMemoryInput = serde_json::from_value(json!({
                "content": changed_content.then_some("unrelated new content"),
                "tags": ["original", "writer-a"],
                "metadata": {"original": true, "writer-a": 1}
            }))
            .expect("valid writer A update");
            if matches!(change, PeerChange::Model) {
                // Change only the vector space: same bytes, dimensions, version and hash.
                assert_eq!(
                    conn.execute(
                        "UPDATE embeddings SET model='other-space' WHERE memory_id=?",
                        [id]
                    )?,
                    1
                );
            } else {
                update_memory(conn, id, &update)?;
            }

            let second = scope.spawn(move || {
                WRITER_GATE.set(Some((blocked_tx, committed_rx)));
                b.storage
                    .connection()
                    .busy_handler(Some(wait_for_first_writer))
                    .unwrap();
                let mut merge = request(VARIANT);
                merge["dedup_mode"] = json!("merge");
                merge["dedup_threshold"] = json!(0.5);
                merge["tags"] = json!(["writer-b"]);
                merge["metadata"] = json!({"writer-b": 2});
                create_via_mcp(&b, 2041, merge)
            });
            // A has uncommitted changes. B can see the pre-A version under WAL
            // and reaches SQLite's busy callback when it attempts to write.
            if let Err(err) = blocked_rx.recv_timeout(WRITER_DEADLINE) {
                return Err(engram::error::EngramError::Storage(format!(
                    "writer B did not reach the contested write: {err}"
                )));
            }
            Ok(second)
        });
        if transaction.is_ok() {
            committed_tx
                .send(())
                .expect("writer B must be waiting for A's commit");
        }
        transaction
            .expect("writer A committed")
            .join()
            .expect("writer B finished")
    });

    // Read back after both operations via another independent SQLite handle.
    let reopened = TestHandler::with_storage(
        Storage::open(config).expect("reopen after commit"),
        a.ctx.embedder.clone(),
    );
    let persisted = call_tool_json(
        &reopened,
        2042,
        "memory_get",
        json!({"id": id, "track_access": false}),
    );
    assert_eq!(scalar_count(&reopened, "SELECT COUNT(*) FROM memories"), 1);
    if matches!(change, PeerChange::Model) {
        assert_eq!(result["error"]["code"], "conflict", "{result}");
        assert_eq!(persisted["version"], 1);
        assert_eq!(tags(&persisted), ["original"]);
        assert_eq!(persisted["metadata"], json!({"original":true}));
        assert_eq!(audit_events(&reopened, "memory_updated"), 0);
    } else if changed_content {
        assert_eq!(
            result["error"]["code"], "conflict",
            "stale target: {result}"
        );
        assert_eq!(persisted["version"], 2);
        assert_eq!(persisted["content"], "unrelated new content");
        assert_eq!(tags(&persisted), ["original", "writer-a"]);
        assert_eq!(
            persisted["metadata"],
            json!({"original": true, "writer-a": 1})
        );
    } else {
        assert_eq!(memory_id(&result), id);
        assert_eq!(persisted["version"], 3);
        assert_eq!(persisted["content"], ORIGINAL);
        assert_eq!(tags(&persisted), ["original", "writer-a", "writer-b"]);
        assert_eq!(
            persisted["metadata"],
            json!({"original": true, "writer-a": 1, "writer-b": 2})
        );
    }
}
