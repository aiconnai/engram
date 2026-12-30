#[cfg(feature = "dream-phase")]
#[test]
fn test_dream_phase_integration() {
    use engram::dream::{run_once_all, DreamConfig};
    use engram::storage::Storage;
    use rusqlite::params;

    let storage = Storage::open_in_memory().unwrap();

    // Insert memories in the past
    storage
        .with_connection(|conn| {
            for i in 0..3 {
                conn.execute(
                    "INSERT INTO memories (content, workspace, created_at, updated_at)
                 VALUES (?, 'default', datetime('now', '-2 days'), datetime('now', '-2 days'))",
                    params![format!(
                        "Rust programming language is safe and fast. Session {}.",
                        i
                    )],
                )?;
            }
            Ok(())
        })
        .unwrap();

    let mut test_config = DreamConfig::default();
    test_config.consolidation.min_age_hours = 24.0;

    // 2. Run Dream Phase
    let report = run_once_all(&storage, &test_config);

    // 3. Verify report
    assert_eq!(report.workspaces.len(), 1);
    assert_eq!(report.workspaces[0].groups_found, 1);
    assert_eq!(report.errors.len(), 0);

    // 4. Verify history table (Slice 5)
    storage
        .with_connection(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM dream_runs", [], |row| row.get(0))?;
            assert_eq!(count, 1);
            Ok(())
        })
        .unwrap();

    // 5. Verify digest memory created (Slice 3)
    storage
        .with_connection(|conn| {
            let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE memory_type = 'summary' AND workspace = 'default'",
            [],
            |row| row.get(0)
        )?;
            assert!(count >= 1);
            Ok(())
        })
        .unwrap();

    // 6. Verify advisory lock (Slice 4)
    // Try to acquire lock with different owner - should fail
    let mut other_config = test_config.clone();
    other_config.owner_id = "other_owner".to_string();

    // Manually acquire lock
    storage
        .with_transaction(|conn| {
            engram::storage::queries::acquire_dream_lock(
                conn,
                "dream_phase_all",
                "manual_owner",
                3600,
            )
        })
        .unwrap();

    let report2 = run_once_all(&storage, &other_config);
    assert_eq!(report2.workspaces.len(), 0);
    assert_eq!(report2.errors.len(), 1);
    assert!(report2.errors[0].contains("lock"));
}

#[cfg(feature = "dream-phase")]
fn test_handler_context(
    storage: engram::storage::Storage,
) -> engram::mcp::handlers::HandlerContext {
    use engram::embedding::EmbeddingCache;
    use engram::mcp::handlers::HandlerContext;
    use engram::search::{FuzzyEngine, SearchConfig, SearchResultCache};
    use parking_lot::Mutex;
    use std::sync::Arc;

    let embedder = engram::embedding::create_embedder(&Default::default()).unwrap();
    HandlerContext {
        storage,
        embedder: embedder.clone(),
        fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
        search_config: SearchConfig::default(),
        realtime: None,
        embedding_cache: Arc::new(EmbeddingCache::default()),
        search_cache: Arc::new(SearchResultCache::new(Default::default())),
        hnsw_index: Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
            engram::search::HnswConfig::new(
                embedder.dimensions(),
                engram::search::VectorMetric::Cosine,
            ),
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

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_tool_dream_run_now() {
    use engram::embedding::EmbeddingCache;
    use engram::mcp::handlers::{dispatch, HandlerContext};
    use engram::search::{FuzzyEngine, SearchConfig, SearchResultCache};
    use engram::storage::Storage;
    use parking_lot::Mutex;
    use serde_json::json;
    use std::sync::Arc;

    let storage = Storage::open_in_memory().unwrap();

    let embedder = engram::embedding::create_embedder(&Default::default()).unwrap();
    let ctx = HandlerContext {
        storage: storage.clone(),
        embedder: embedder.clone(),
        fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
        search_config: SearchConfig::default(),
        realtime: None,
        embedding_cache: Arc::new(EmbeddingCache::default()),
        search_cache: Arc::new(SearchResultCache::new(Default::default())),
        hnsw_index: Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
            engram::search::HnswConfig::new(
                embedder.dimensions(),
                engram::search::VectorMetric::Cosine,
            ),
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
    };

    let result = dispatch(&ctx, "dream_run_now", json!({}));

    assert_eq!(result.get("status").unwrap(), "success");
    assert!(result.get("report").is_some());
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_tool_dream_run_now_dry_run_without_workspace_performs_zero_writes() {
    use engram::mcp::handlers::dispatch;
    use engram::storage::queries::create_memory;
    use engram::storage::Storage;
    use engram::types::CreateMemoryInput;
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    // Seed multiple workspaces with overlapping old memories + stale coactivation edge.
    let (m1, m2) = storage
        .with_transaction(|conn| {
            let mut ids = Vec::new();
            for (ws, text) in [
                (
                    "default",
                    "rust sqlite wal replication concurrency lock discipline guide",
                ),
                (
                    "default",
                    "rust sqlite wal replication concurrency lock discipline checklist",
                ),
                (
                    "ws_other",
                    "rust sqlite wal replication concurrency lock discipline handbook",
                ),
                (
                    "ws_other",
                    "rust sqlite wal replication concurrency lock discipline playbook",
                ),
            ] {
                let m = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: text.to_string(),
                        workspace: Some(ws.to_string()),
                        ..Default::default()
                    },
                )?;
                conn.execute(
                    "UPDATE memories SET created_at = '2020-01-01T00:00:00Z' WHERE id = ?1",
                    rusqlite::params![m.id],
                )?;
                ids.push(m.id);
            }
            conn.execute(
                "INSERT INTO coactivation_edges (from_id, to_id, strength, coactivation_count, last_coactivated)
                 VALUES (?1, ?2, 0.8, 1, '2020-01-01T00:00:00.000Z')",
                rusqlite::params![ids[0].min(ids[1]), ids[0].max(ids[1])],
            )?;
            Ok((ids[0].min(ids[1]), ids[0].max(ids[1])))
        })
        .unwrap();

    let (before_data_version, before_queue, before_events): (i64, i64, i64) = storage
        .with_connection(|conn| {
            let dv: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
            let q: i64 =
                conn.query_row("SELECT COUNT(*) FROM embedding_queue", [], |r| r.get(0))?;
            let ev: i64 = conn.query_row("SELECT COUNT(*) FROM memory_events", [], |r| r.get(0))?;
            Ok((dv, q, ev))
        })
        .unwrap();

    let ctx = test_handler_context(storage.clone());
    let result = dispatch(&ctx, "dream_run_now", json!({"dry_run": true}));

    assert_eq!(result.get("status").unwrap(), "success");
    assert_eq!(result.get("dry_run").unwrap(), true);

    let (
        active_count,
        archived_count,
        total_count,
        dream_runs_count,
        dream_locks_count,
        consolidation_runs_count,
        coact_strength,
        after_queue,
        after_events,
        after_data_version,
    ): (i64, i64, i64, i64, i64, i64, f64, i64, i64, i64) = storage
        .with_connection(|conn| {
            let active: i64 = conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE lifecycle_state = 'active'",
                [],
                |r| r.get(0),
            )?;
            let archived: i64 = conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE lifecycle_state = 'archived'",
                [],
                |r| r.get(0),
            )?;
            let total: i64 = conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
            let runs: i64 = conn.query_row("SELECT COUNT(*) FROM dream_runs", [], |r| r.get(0))?;
            let locks: i64 =
                conn.query_row("SELECT COUNT(*) FROM dream_locks", [], |r| r.get(0))?;
            let cons_runs: i64 =
                conn.query_row("SELECT COUNT(*) FROM consolidation_runs", [], |r| r.get(0))?;
            let strength: f64 = conn.query_row(
                "SELECT strength FROM coactivation_edges WHERE from_id = ?1 AND to_id = ?2",
                rusqlite::params![m1, m2],
                |r| r.get(0),
            )?;
            let q: i64 =
                conn.query_row("SELECT COUNT(*) FROM embedding_queue", [], |r| r.get(0))?;
            let ev: i64 = conn.query_row("SELECT COUNT(*) FROM memory_events", [], |r| r.get(0))?;
            let dv: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
            Ok((
                active, archived, total, runs, locks, cons_runs, strength, q, ev, dv,
            ))
        })
        .unwrap();
    assert_eq!(active_count, 4, "dry_run must not archive memories");
    assert_eq!(archived_count, 0, "dry_run must archive zero memories");
    assert_eq!(total_count, 4, "dry_run must not create digest memories");
    assert_eq!(dream_runs_count, 0, "dry_run must not persist dream_runs");
    assert_eq!(dream_locks_count, 0, "dry_run must not write dream_locks");
    assert_eq!(
        consolidation_runs_count, 0,
        "dry_run must not write consolidation_runs"
    );
    assert!(
        (coact_strength - 0.8).abs() < 1e-9,
        "dry_run must not decay coactivation_edges"
    );
    assert_eq!(after_queue, before_queue, "dry_run must not enqueue jobs");
    assert_eq!(after_events, before_events, "dry_run must not emit events");
    assert_eq!(after_data_version, before_data_version);
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_w0_01_restricted_principal_cannot_bypass_workspace_auth_via_decoy_filter() {
    use engram::auth::{AuthContext, TransportPrincipal};
    use engram::mcp::handlers::dispatch;
    use engram::storage::Storage;
    use rusqlite::params;
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    // Seed memories and coactivation_edges in BOTH ws_a (1 edge) and ws_b (1 edge)
    // so global coactivation_edges count is 2 while ws_a's scoped count is 1.
    storage
        .with_connection(|conn| {
            let now = "2026-12-27T00:00:00Z";
            for (content, ws, mtype, ev_time, trigger) in [
                ("alpha 1", "ws_a", "note", None, None),
                ("alpha 2", "ws_a", "note", None, None),
                ("alpha episodic", "ws_a", "episodic", Some(now), None),
                ("alpha proc", "ws_a", "procedural", None, Some("deploy")),
                ("beta 1", "ws_b", "note", None, None),
                ("beta 2", "ws_b", "note", None, None),
                ("beta secret episodic", "ws_b", "episodic", Some(now), None),
                ("beta secret proc", "ws_b", "procedural", None, Some("deploy")),
            ] {
                conn.execute(
                    "INSERT INTO memories (content, memory_type, workspace, importance, event_time, trigger_pattern, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 0.5, ?4, ?5, ?6, ?6)",
                    params![content, mtype, ws, ev_time, trigger, now],
                )?;
            }
            let a1: i64 = conn.query_row("SELECT id FROM memories WHERE content = 'alpha 1'", [], |r| r.get(0))?;
            let a2: i64 = conn.query_row("SELECT id FROM memories WHERE content = 'alpha 2'", [], |r| r.get(0))?;
            let b1: i64 = conn.query_row("SELECT id FROM memories WHERE content = 'beta 1'", [], |r| r.get(0))?;
            let b2: i64 = conn.query_row("SELECT id FROM memories WHERE content = 'beta 2'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO coactivation_edges (from_id, to_id, strength, last_coactivated, coactivation_count)
                 VALUES (?1, ?2, 0.9, ?3, 1), (?4, ?5, 0.9, ?3, 1)",
                params![a1, a2, now, b1, b2],
            )?;
            Ok(())
        })
        .unwrap();

    let mut ctx = test_handler_context(storage.clone());
    let mut auth = AuthContext::system();
    auth.namespace = Some("ws_a".to_string());
    ctx.principal = Some(TransportPrincipal::StoredToken(auth));

    // Decoy filters.workspace AND decoy plural workspaces MUST NOT satisfy omitted workspace
    // on tools that do not enforce those fields; every denial must be structured `permission_denied`.
    for (tool, args) in [
        (
            "dream_run_now",
            json!({"dry_run": true, "filters": {"workspace": "ws_a"}}),
        ),
        (
            "dream_run_now",
            json!({"dry_run": true, "workspaces": ["ws_a"]}),
        ),
        (
            "memory_archive_old",
            json!({"dry_run": true, "filters": {"workspace": "ws_a"}}),
        ),
        (
            "dream_consolidation_status",
            json!({"filters": {"workspace": "ws_a"}}),
        ),
        (
            "dream_consolidation_status",
            json!({"workspaces": ["ws_a"]}),
        ),
        ("dream_insights", json!({"filters": {"workspace": "ws_a"}})),
        (
            "dream_create",
            json!({"run": false, "filters": {"workspace": "ws_a"}}),
        ),
        ("dream_list", json!({"filters": {"workspace": "ws_a"}})),
        (
            "dream_candidates_list",
            json!({"filters": {"workspace": "ws_a"}}),
        ),
        (
            "memory_consolidation_history",
            json!({"filters": {"workspace": "ws_a"}}),
        ),
        (
            "memory_create",
            json!({"content": "decoy create", "filters": {"workspace": "ws_a"}}),
        ),
        (
            "memory_create_daily",
            json!({"content": "decoy daily", "filters": {"workspace": "ws_a"}}),
        ),
        (
            "memory_create_daily",
            json!({"content": "decoy daily plural", "workspaces": ["ws_a"]}),
        ),
        (
            "memory_create_episodic",
            json!({
                "content": "decoy episodic",
                "event_time": "2026-12-27T00:00:00Z",
                "filters": {"workspace": "ws_a"}
            }),
        ),
        (
            "memory_create_procedural",
            json!({
                "content": "decoy procedural",
                "trigger_pattern": "when decoy",
                "filters": {"workspace": "ws_a"}
            }),
        ),
        (
            "memory_create_section",
            json!({"title": "decoy section", "filters": {"workspace": "ws_a"}}),
        ),
        (
            "context_seed",
            json!({
                "facts": [{"content": "decoy seed"}],
                "filters": {"workspace": "ws_a"}
            }),
        ),
        (
            "memory_council",
            json!({
                "prompt": "decoy council",
                "persist": true,
                "filters": {"workspace": "ws_a"}
            }),
        ),
        ("memory_get_timeline", json!({"workspaces": ["ws_a"]})),
        ("memory_get_procedures", json!({"workspaces": ["ws_a"]})),
        ("memory_list", json!({})),
        ("memory_list", json!({"workspaces": ["ws_a", "ws_b"]})),
    ] {
        let resp = dispatch(&ctx, tool, args);
        assert_eq!(
            resp["error"]["code"], "permission_denied",
            "restricted principal must receive structured permission_denied on {tool}: {resp}"
        );
    }

    // `memory_list` with plural `workspaces: ["ws_a"]` MUST filter in SQL and never leak `ws_b`.
    let listed = dispatch(&ctx, "memory_list", json!({"workspaces": ["ws_a"]}));
    let listed_arr = listed
        .as_array()
        .expect("memory_list with authorized workspaces must return array");
    assert!(!listed_arr.is_empty());
    assert!(
        listed_arr.iter().all(|m| m["workspace"] == "ws_a"),
        "memory_list leaked foreign workspace: {listed}"
    );
    assert!(
        !listed.to_string().contains("beta"),
        "memory_list leaked ws_b content: {listed}"
    );

    // Explicit singular workspace on timeline and procedures returns ONLY ws_a records.
    let timeline = dispatch(&ctx, "memory_get_timeline", json!({"workspace": "ws_a"}));
    let tl_arr = timeline.as_array().expect("timeline array");
    assert_eq!(tl_arr.len(), 1, "{timeline}");
    assert_eq!(tl_arr[0]["content"], "alpha episodic");

    let procs = dispatch(&ctx, "memory_get_procedures", json!({"workspace": "ws_a"}));
    let proc_arr = procs.as_array().expect("procedures array");
    assert_eq!(proc_arr.len(), 1, "{procs}");
    assert_eq!(proc_arr[0]["content"], "alpha proc");

    // Verify ZERO writes leaked into "default".
    let default_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE workspace = 'default'",
                [],
                |r| r.get(0),
            )
            .map_err(engram::error::EngramError::Database)
        })
        .unwrap();
    assert_eq!(
        default_count, 0,
        "no decoy call may write into default workspace"
    );

    // Explicit allowed workspace MUST succeed and return workspace-scoped metrics (1 edge, not 2).
    let status = dispatch(
        &ctx,
        "dream_consolidation_status",
        json!({"workspace": "ws_a"}),
    );
    assert_eq!(status["status"], "success", "{status}");
    assert_eq!(
        status["metrics"]["coactivation_edges"], 1,
        "dream_consolidation_status must scope coactivation_edges to authorized workspace: {status}"
    );

    let allowed_daily = dispatch(
        &ctx,
        "memory_create_daily",
        json!({"content": "authorized daily note", "workspace": "ws_a"}),
    );
    assert_eq!(allowed_daily["workspace"], "ws_a", "{allowed_daily}");

    let allowed = dispatch(
        &ctx,
        "dream_run_now",
        json!({"workspace": "ws_a", "dry_run": true}),
    );
    assert_eq!(allowed.get("status").unwrap(), "success", "{allowed}");
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_dream_candidate_review_and_apply() {
    use engram::embedding::EmbeddingCache;
    use engram::mcp::handlers::{dispatch, HandlerContext};
    use engram::search::{FuzzyEngine, SearchConfig, SearchResultCache};
    use engram::storage::Storage;
    use parking_lot::Mutex;
    use rusqlite::params;
    use serde_json::json;
    use std::sync::Arc;

    let storage = Storage::open_in_memory().unwrap();
    storage
        .with_connection(|conn| {
            for content in [
                "Release checklist requires local CI before merge.",
                "Huly owns issue metadata for implementation planning.",
            ] {
                conn.execute(
                    "INSERT INTO memories (content, workspace, importance, created_at, updated_at)
                     VALUES (?1, 'default', 0.8, datetime('now'), datetime('now'))",
                    params![content],
                )?;
            }
            Ok(())
        })
        .unwrap();

    let embedder = engram::embedding::create_embedder(&Default::default()).unwrap();
    let ctx = HandlerContext {
        storage: storage.clone(),
        embedder: embedder.clone(),
        fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
        search_config: SearchConfig::default(),
        realtime: None,
        embedding_cache: Arc::new(EmbeddingCache::default()),
        search_cache: Arc::new(SearchResultCache::new(Default::default())),
        hnsw_index: Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
            engram::search::HnswConfig::new(
                embedder.dimensions(),
                engram::search::VectorMetric::Cosine,
            ),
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
    };

    let create = dispatch(
        &ctx,
        "dream_create",
        json!({
            "job_id": "mcp-dream-job",
            "workspace": "default",
            "run": true,
            "max_candidates": 1
        }),
    );
    assert_eq!(create.get("status").unwrap(), "success");
    let candidate_id = create["report"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();

    let listed = dispatch(
        &ctx,
        "dream_candidates_list",
        json!({"job_id": "mcp-dream-job", "review_state": "pending"}),
    );
    assert_eq!(listed["count"], 1);

    let reviewed = dispatch(
        &ctx,
        "dream_candidate_review",
        json!({"id": candidate_id, "review_state": "accepted"}),
    );
    assert_eq!(reviewed.get("status").unwrap(), "success");

    let dry_run = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": reviewed["candidate"]["id"], "dry_run": true}),
    );
    assert_eq!(dry_run.get("status").unwrap(), "dry_run");

    let before_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    let applied = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": reviewed["candidate"]["id"], "confirm": true}),
    );
    assert_eq!(applied.get("status").unwrap(), "completed");
    let after_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(after_count, before_count + 1);

    let applied_again = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": reviewed["candidate"]["id"], "confirm": true}),
    );
    assert_eq!(applied_again.get("status").unwrap(), "already_applied");
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_memory_agent_writeback_requires_review_before_canonical_apply() {
    use engram::mcp::handlers::dispatch;
    use engram::storage::Storage;
    use rusqlite::params;
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    let source_id: i64 = storage
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO memories (content, workspace, importance, created_at, updated_at)
                 VALUES ('Source fact for agent writeback.', 'default', 0.8, datetime('now'), datetime('now'))",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();
    let ctx = test_handler_context(storage.clone());

    let missing_evidence = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({"proposed_content": "Agent-generated fact without evidence."}),
    );
    assert!(
        missing_evidence.get("error").is_some(),
        "agent writeback should require evidence, got {missing_evidence:?}"
    );

    let dry_run = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "proposed_content": "Agent-generated summary pending review.",
            "source_memory_ids": [source_id]
        }),
    );
    assert_eq!(dry_run.get("status").unwrap(), "dry_run");
    assert_eq!(dry_run["canonical_memory_mutated"], json!(false));
    assert_eq!(
        dry_run["candidate"]["candidate"]["kind"], "agent_writeback",
        "dry-run and live responses should expose the same candidate wrapper shape"
    );
    assert_eq!(dry_run["candidate"]["candidate"]["review_state"], "pending");
    assert_eq!(
        dry_run["candidate"]["sources"]
            .as_array()
            .expect("dry-run candidate sources")
            .len(),
        1
    );

    let unconfirmed = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "proposed_content": "Agent-generated summary pending review.",
            "source_memory_ids": [source_id],
            "dry_run": false
        }),
    );
    assert!(
        unconfirmed.get("error").is_some(),
        "live agent writeback should require confirm=true, got {unconfirmed:?}"
    );

    let before_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    let created = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "candidate_id": "agent-writeback-candidate-1",
            "job_id": "agent-writeback-job-1",
            "workspace": "default",
            "proposed_content": "Agent-generated summary pending review.",
            "source_memory_ids": [source_id],
            "evidence": [{
                "source_type": "session",
                "source_id": "session-1",
                "source_ref": "session:1",
                "evidence": {"excerpt": "Agent observed the source fact."}
            }],
            "dry_run": false,
            "confirm": true
        }),
    );
    assert_eq!(created.get("status").unwrap(), "success");
    assert_eq!(created["canonical_memory_mutated"], json!(false));
    assert_eq!(created["candidate"]["candidate"]["kind"], "agent_writeback");
    assert_eq!(created["candidate"]["candidate"]["review_state"], "pending");
    assert_eq!(
        created["candidate"]["sources"]
            .as_array()
            .expect("candidate sources")
            .len(),
        2
    );
    let after_create_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(
        after_create_count, before_count,
        "pending writeback creation must not mutate canonical memory"
    );
    let job_status: String = storage
        .with_connection(|conn| {
            conn.query_row(
                "SELECT status FROM dream_jobs WHERE id = 'agent-writeback-job-1'",
                [],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(
        job_status, "completed",
        "synthetic agent writeback jobs should not remain permanently pending"
    );

    let fetched = dispatch(
        &ctx,
        "dream_candidate_get",
        json!({"id": "agent-writeback-candidate-1"}),
    );
    assert_eq!(
        fetched["candidate"]["sources"]
            .as_array()
            .expect("fetched candidate sources")
            .len(),
        2
    );

    let premature_apply = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "agent-writeback-candidate-1", "confirm": true}),
    );
    assert!(
        premature_apply.get("error").is_some(),
        "pending agent writeback must be reviewed before apply, got {premature_apply:?}"
    );

    let reviewed = dispatch(
        &ctx,
        "dream_candidate_review",
        json!({"id": "agent-writeback-candidate-1", "review_state": "accepted"}),
    );
    assert_eq!(reviewed.get("status").unwrap(), "success");

    let apply_dry_run = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "agent-writeback-candidate-1", "dry_run": true}),
    );
    assert_eq!(apply_dry_run.get("status").unwrap(), "dry_run");
    assert_eq!(
        apply_dry_run["planned"]["kind"].as_str(),
        Some("agent_writeback")
    );

    let applied = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "agent-writeback-candidate-1", "confirm": true}),
    );
    assert_eq!(applied.get("status").unwrap(), "completed");
    let applied_memory_id = applied["application"]["canonical_memory_ids"][0]
        .as_i64()
        .expect("applied canonical memory id");
    let applied_memory_type: String = storage
        .with_connection(|conn| {
            conn.query_row(
                "SELECT memory_type FROM memories WHERE id = ?1",
                params![applied_memory_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(
        applied_memory_type, "learning",
        "agent_writeback candidates should map to a deliberate memory type"
    );
    let after_apply_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(after_apply_count, before_count + 1);
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_memory_agent_writeback_rejects_reuse_and_spoofing() {
    use engram::mcp::handlers::dispatch;
    use engram::storage::{create_dream_job, NewDreamJob, Storage};
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    let source_id: i64 = storage
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO memories (content, workspace, importance, created_at, updated_at)
                 VALUES ('Source fact for reuse guard.', 'default', 0.8, datetime('now'), datetime('now'))",
                [],
            )?;
            let source_id = conn.last_insert_rowid();
            create_dream_job(
                conn,
                &NewDreamJob {
                    id: Some("normal-dream-job"),
                    workspace: "default",
                    instructions: Some("ordinary dream job"),
                    model_profile: None,
                    input_summary: &json!({"created_by": "dream_create"}),
                },
            )?;
            Ok(source_id)
        })
        .unwrap();
    let ctx = test_handler_context(storage.clone());

    let reused_normal_job = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "candidate_id": "reuse-normal-job-candidate",
            "job_id": "normal-dream-job",
            "proposed_content": "Agent writeback must not attach to ordinary dream jobs.",
            "source_memory_ids": [source_id],
            "dry_run": false,
            "confirm": true
        }),
    );
    let normal_job_error = reused_normal_job["error"]
        .as_str()
        .expect("ordinary job reuse should fail");
    assert!(
        normal_job_error.contains("not an agent writeback job"),
        "expected origin guard error, got {reused_normal_job}"
    );

    let created = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "candidate_id": "duplicate-agent-writeback-candidate",
            "job_id": "duplicate-agent-writeback-job",
            "proposed_content": "Agent writeback with duplicate candidate guard.",
            "source_memory_ids": [source_id],
            "dry_run": false,
            "confirm": true
        }),
    );
    assert_eq!(created.get("status").unwrap(), "success");

    let duplicate_candidate = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "candidate_id": "duplicate-agent-writeback-candidate",
            "job_id": "duplicate-agent-writeback-job-2",
            "proposed_content": "Duplicate candidate should return a clean conflict.",
            "source_memory_ids": [source_id],
            "dry_run": false,
            "confirm": true
        }),
    );
    let duplicate_error = duplicate_candidate["error"]
        .as_str()
        .expect("duplicate candidate should fail");
    assert!(
        duplicate_error.contains("dream candidate already exists"),
        "duplicate error should be domain-level, got {duplicate_candidate}"
    );
    assert!(
        !duplicate_error.contains("UNIQUE constraint") && !duplicate_error.contains("SQLITE"),
        "duplicate error should not leak raw SQL details: {duplicate_candidate}"
    );

    let reused_completed_job = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "candidate_id": "reuse-completed-job-candidate",
            "job_id": "duplicate-agent-writeback-job",
            "proposed_content": "Completed synthetic jobs must not be reused.",
            "source_memory_ids": [source_id],
            "dry_run": false,
            "confirm": true
        }),
    );
    let completed_job_error = reused_completed_job["error"]
        .as_str()
        .expect("completed job reuse should fail");
    assert!(
        completed_job_error.contains("must be pending"),
        "expected status guard error, got {reused_completed_job}"
    );

    let spoofed_metadata = dispatch(
        &ctx,
        "memory_agent_writeback",
        json!({
            "proposed_content": "Reserved metadata keys must not be spoofed by casing.",
            "source_memory_ids": [source_id],
            "metadata": {
                "Origin": "user-controlled",
                "review_required": false
            }
        }),
    );
    let spoof_error = spoofed_metadata["error"]
        .as_str()
        .expect("reserved metadata spoofing should fail");
    assert!(
        spoof_error.contains("reserved metadata key"),
        "expected reserved metadata error, got {spoofed_metadata}"
    );
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_apply_create_and_ignore_candidates_without_targets() {
    use engram::mcp::handlers::dispatch;
    use engram::storage::{
        create_dream_candidate, create_dream_job, NewDreamCandidate, NewDreamJob, Storage,
    };
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    storage
        .with_connection(|conn| {
            create_dream_job(
                conn,
                &NewDreamJob {
                    id: Some("manual-no-target-job"),
                    workspace: "default",
                    instructions: Some("manual candidate contract regression"),
                    model_profile: None,
                    input_summary: &json!({}),
                },
            )?;
            create_dream_candidate(
                conn,
                &NewDreamCandidate {
                    id: Some("manual-create-no-targets"),
                    job_id: "manual-no-target-job",
                    workspace: "default",
                    kind: "summary",
                    proposed_action: "create",
                    confidence: 0.8,
                    freshness_state: "current",
                    content_preview: "Manual summary candidate.",
                    proposed_content: Some("Manual summary candidate."),
                    reason_codes: &json!(["manual_regression"]),
                    policy_explanation: &json!({}),
                    metadata: &json!({}),
                },
            )?;
            create_dream_candidate(
                conn,
                &NewDreamCandidate {
                    id: Some("manual-ignore-no-targets"),
                    job_id: "manual-no-target-job",
                    workspace: "default",
                    kind: "stale_fact",
                    proposed_action: "ignore",
                    confidence: 0.5,
                    freshness_state: "unknown",
                    content_preview: "Reviewer intentionally closes this candidate.",
                    proposed_content: None,
                    reason_codes: &json!(["manual_regression"]),
                    policy_explanation: &json!({}),
                    metadata: &json!({}),
                },
            )?;
            Ok(())
        })
        .unwrap();

    let ctx = test_handler_context(storage.clone());
    for id in ["manual-create-no-targets", "manual-ignore-no-targets"] {
        let reviewed = dispatch(
            &ctx,
            "dream_candidate_review",
            json!({"id": id, "review_state": "accepted"}),
        );
        assert_eq!(reviewed.get("status").unwrap(), "success");
    }

    let create_dry_run = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "manual-create-no-targets", "dry_run": true}),
    );
    assert_eq!(create_dry_run.get("status").unwrap(), "dry_run");
    assert_eq!(
        create_dry_run["planned"]["target_memory_ids"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let before_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    let created = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "manual-create-no-targets", "confirm": true}),
    );
    assert_eq!(created.get("status").unwrap(), "completed");

    let after_create_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(after_create_count, before_count + 1);

    let ignore_dry_run = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "manual-ignore-no-targets", "dry_run": true}),
    );
    assert_eq!(ignore_dry_run.get("status").unwrap(), "dry_run");
    assert_eq!(
        ignore_dry_run["planned"]["target_memory_ids"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        ignore_dry_run["planned"]["will_mutate_canonical_memory"],
        json!(false)
    );

    let ignored = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "manual-ignore-no-targets", "confirm": true}),
    );
    assert_eq!(ignored.get("status").unwrap(), "completed");
    let after_ignore_count: i64 = storage
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(after_ignore_count, after_create_count);
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_expire_candidate_does_not_apply_when_target_is_no_longer_active() {
    use engram::mcp::handlers::dispatch;
    use engram::storage::{
        create_dream_candidate, create_dream_job, get_dream_candidate, NewDreamCandidate,
        NewDreamJob, Storage,
    };
    use rusqlite::params;
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    let target_id: i64 = storage
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO memories (content, workspace, importance, created_at, updated_at)
                 VALUES ('Temporary note to expire.', 'default', 0.4, datetime('now'), datetime('now'))",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();

    storage
        .with_connection(|conn| {
            create_dream_job(
                conn,
                &NewDreamJob {
                    id: Some("expire-race-job"),
                    workspace: "default",
                    instructions: Some("expire race regression"),
                    model_profile: None,
                    input_summary: &json!({}),
                },
            )?;
            create_dream_candidate(
                conn,
                &NewDreamCandidate {
                    id: Some("expire-race-candidate"),
                    job_id: "expire-race-job",
                    workspace: "default",
                    kind: "stale_fact",
                    proposed_action: "expire",
                    confidence: 0.9,
                    freshness_state: "expired",
                    content_preview: "Temporary note to expire.",
                    proposed_content: None,
                    reason_codes: &json!(["expired_memory"]),
                    policy_explanation: &json!({}),
                    metadata: &json!({
                        "target_memory_ids": [target_id],
                        "expiration_reason": "regression_target"
                    }),
                },
            )?;
            Ok(())
        })
        .unwrap();

    let ctx = test_handler_context(storage.clone());
    let reviewed = dispatch(
        &ctx,
        "dream_candidate_review",
        json!({"id": "expire-race-candidate", "review_state": "accepted"}),
    );
    assert_eq!(reviewed.get("status").unwrap(), "success");

    storage
        .with_connection(|conn| {
            conn.execute(
                "UPDATE memories SET valid_to = datetime('now') WHERE id = ?1",
                params![target_id],
            )?;
            Ok(())
        })
        .unwrap();

    let applied = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "expire-race-candidate", "confirm": true}),
    );
    assert!(
        applied.get("error").is_some(),
        "stale expire target should return an error, got {applied:?}"
    );

    let candidate = storage
        .with_connection(|conn| get_dream_candidate(conn, "expire-race-candidate"))
        .unwrap()
        .expect("candidate exists");
    assert_eq!(candidate.review_state, "accepted");
    assert!(candidate.application_result.is_none());
    assert!(candidate.applied_at.is_none());
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_merge_candidate_uses_derived_from_edges_without_superseding_sources() {
    use engram::mcp::handlers::dispatch;
    use engram::storage::{
        create_dream_candidate, create_dream_job, NewDreamCandidate, NewDreamJob, Storage,
    };
    use rusqlite::params;
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    let (source_a, source_b): (i64, i64) = storage
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO memories (content, workspace, importance, created_at, updated_at)
                 VALUES ('Source memory A.', 'default', 0.7, datetime('now'), datetime('now'))",
                [],
            )?;
            let source_a = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO memories (content, workspace, importance, created_at, updated_at)
                 VALUES ('Source memory B.', 'default', 0.7, datetime('now'), datetime('now'))",
                [],
            )?;
            Ok((source_a, conn.last_insert_rowid()))
        })
        .unwrap();

    storage
        .with_connection(|conn| {
            create_dream_job(
                conn,
                &NewDreamJob {
                    id: Some("merge-edge-job"),
                    workspace: "default",
                    instructions: Some("merge edge regression"),
                    model_profile: None,
                    input_summary: &json!({}),
                },
            )?;
            create_dream_candidate(
                conn,
                &NewDreamCandidate {
                    id: Some("merge-edge-candidate"),
                    job_id: "merge-edge-job",
                    workspace: "default",
                    kind: "merge",
                    proposed_action: "merge",
                    confidence: 0.86,
                    freshness_state: "current",
                    content_preview: "Merged source memory.",
                    proposed_content: Some("Merged source memory."),
                    reason_codes: &json!(["merge_related_context"]),
                    policy_explanation: &json!({}),
                    metadata: &json!({"target_memory_ids": [source_a, source_b]}),
                },
            )?;
            Ok(())
        })
        .unwrap();

    let ctx = test_handler_context(storage.clone());
    let reviewed = dispatch(
        &ctx,
        "dream_candidate_review",
        json!({"id": "merge-edge-candidate", "review_state": "accepted"}),
    );
    assert_eq!(reviewed.get("status").unwrap(), "success");

    let applied = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "merge-edge-candidate", "confirm": true}),
    );
    assert_eq!(applied.get("status").unwrap(), "completed");
    let merged_id = applied["application"]["canonical_memory_ids"][0]
        .as_i64()
        .expect("merged canonical memory id");

    storage
        .with_connection(|conn| {
            let derived_edges: i64 = conn.query_row(
                "SELECT COUNT(*)
                 FROM crossrefs
                 WHERE from_id = ?1
                   AND to_id IN (?2, ?3)
                   AND edge_type = 'derived_from'
                   AND valid_to IS NULL",
                params![merged_id, source_a, source_b],
                |row| row.get(0),
            )?;
            assert_eq!(derived_edges, 2);

            let supersedes_edges: i64 = conn.query_row(
                "SELECT COUNT(*)
                 FROM crossrefs
                 WHERE from_id = ?1
                   AND to_id IN (?2, ?3)
                   AND edge_type = 'supersedes'
                   AND valid_to IS NULL",
                params![merged_id, source_a, source_b],
                |row| row.get(0),
            )?;
            assert_eq!(supersedes_edges, 0);

            let active_sources: i64 = conn.query_row(
                "SELECT COUNT(*)
                 FROM memories
                 WHERE id IN (?1, ?2)
                   AND valid_to IS NULL
                   AND COALESCE(lifecycle_state, 'active') = 'active'",
                params![source_a, source_b],
                |row| row.get(0),
            )?;
            assert_eq!(active_sources, 2);
            Ok(())
        })
        .unwrap();
}

#[cfg(feature = "dream-phase")]
#[test]
fn test_mcp_dream_promotion_enqueues_embedding_job_and_drains() {
    use engram::mcp::handlers::dispatch;
    use engram::storage::{
        create_dream_candidate, create_dream_job, health_check_storage, DerivedIndexStatus,
        NewDreamCandidate, NewDreamJob, Storage,
    };
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    storage
        .with_connection(|conn| {
            create_dream_job(
                conn,
                &NewDreamJob {
                    id: Some("embed-job"),
                    workspace: "default",
                    instructions: Some("promotion must be embedded"),
                    model_profile: None,
                    input_summary: &json!({}),
                },
            )?;
            create_dream_candidate(
                conn,
                &NewDreamCandidate {
                    id: Some("embed-candidate"),
                    job_id: "embed-job",
                    workspace: "default",
                    kind: "summary",
                    proposed_action: "create",
                    confidence: 0.8,
                    freshness_state: "current",
                    content_preview: "Promoted summary to embed.",
                    proposed_content: Some("Promoted summary to embed."),
                    reason_codes: &json!(["embedding_regression"]),
                    policy_explanation: &json!({}),
                    metadata: &json!({}),
                },
            )?;
            Ok(())
        })
        .unwrap();

    let ctx = test_handler_context(storage.clone());
    let reviewed = dispatch(
        &ctx,
        "dream_candidate_review",
        json!({"id": "embed-candidate", "review_state": "accepted"}),
    );
    assert_eq!(reviewed.get("status").unwrap(), "success");
    let applied = dispatch(
        &ctx,
        "dream_candidate_apply",
        json!({"id": "embed-candidate", "confirm": true}),
    );
    assert_eq!(applied.get("status").unwrap(), "completed");

    let embeddings_health = |storage: &Storage| {
        health_check_storage(storage)
            .unwrap()
            .derived_indexes
            .into_iter()
            .find(|index| index.name == "embeddings")
            .unwrap()
    };
    let pending = embeddings_health(&storage);
    assert_eq!(
        pending.pending_count, 1,
        "promoted memory needs a pending job"
    );
    assert_eq!(pending.status, DerivedIndexStatus::Backlogged);

    engram::embedding::drain_pending_embeddings(&storage, ctx.embedder.as_ref(), 10).unwrap();
    assert_eq!(
        embeddings_health(&storage).status,
        DerivedIndexStatus::Healthy
    );
}

#[test]
fn test_mcp_memory_list_compact_rejects_malformed_params_without_workspace_bypass() {
    use engram::auth::{AuthContext, TransportPrincipal};
    use engram::mcp::handlers::dispatch;
    use engram::storage::queries::create_memory;
    use engram::storage::Storage;
    use engram::types::CreateMemoryInput;
    use serde_json::json;

    let storage = Storage::open_in_memory().unwrap();
    storage
        .with_connection(|conn| {
            create_memory(
                conn,
                &CreateMemoryInput {
                    content: "alpha compact secret".to_string(),
                    workspace: Some("ws_a".to_string()),
                    ..Default::default()
                },
            )?;
            create_memory(
                conn,
                &CreateMemoryInput {
                    content: "beta compact secret".to_string(),
                    workspace: Some("ws_b".to_string()),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .unwrap();

    let mut ctx = test_handler_context(storage);
    let mut auth = AuthContext::system();
    auth.namespace = Some("ws_a".to_string());
    ctx.principal = Some(TransportPrincipal::StoredToken(auth));

    // P4-05: an invalid unrelated option (e.g. `limit: "bad"`) must return an explicit
    // invalid_params error instead of falling back to `ListOptions::default()` and leaking ws_b.
    let bad_resp = dispatch(
        &ctx,
        "memory_list_compact",
        json!({"workspace": "ws_a", "limit": "bad"}),
    );
    assert_eq!(
        bad_resp["error"]["code"], "invalid_params",
        "malformed options must return invalid_params, never unscoped fallback: {bad_resp}"
    );
    assert!(
        !bad_resp.to_string().contains("beta compact secret"),
        "malformed memory_list_compact must never leak foreign workspace content: {bad_resp}"
    );

    // Omitting workspace completely for a restricted principal must fail closed.
    let denied = dispatch(&ctx, "memory_list_compact", json!({}));
    assert_eq!(
        denied["error"]["code"], "permission_denied",
        "restricted principal omitting workspace must be denied: {denied}"
    );

    // Valid singular workspace returns strictly ws_a entries.
    let ok_single = dispatch(&ctx, "memory_list_compact", json!({"workspace": "ws_a"}));
    assert!(
        ok_single.to_string().contains("alpha compact secret"),
        "authorized ws_a entry expected: {ok_single}"
    );
    assert!(
        !ok_single.to_string().contains("beta compact secret"),
        "foreign ws_b entry must never appear: {ok_single}"
    );

    // Plural `workspaces` is not advertised on `memory_list_compact`, so dispatcher fails closed.
    let denied_plural = dispatch(&ctx, "memory_list_compact", json!({"workspaces": ["ws_a"]}));
    assert_eq!(
        denied_plural["error"]["code"], "permission_denied",
        "unadvertised plural workspaces claim on memory_list_compact must fail closed: {denied_plural}"
    );
}
