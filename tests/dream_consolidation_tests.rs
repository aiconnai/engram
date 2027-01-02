//! Integration tests for Autonomous Sleep-Time Dream & Memory Consolidation Worker (RFC 0008).

#[cfg(feature = "dream-phase")]
mod tests {
    use parking_lot::Mutex;
    use std::sync::Arc;

    use engram::dream::{DreamPipeline, DreamPipelineConfig};
    use engram::embedding::{create_embedder, EmbeddingCache};
    use engram::mcp::handlers::dream::{dream_consolidation_status, dream_insights, dream_run_now};
    use engram::mcp::handlers::HandlerContext;
    use engram::search::{FuzzyEngine, SearchConfig, SearchResultCache};
    use engram::storage::queries::{create_memory, get_memory, list_memories};
    use engram::storage::Storage;
    use engram::types::{CreateMemoryInput, LifecycleState, ListOptions, MemoryType};
    use serde_json::json;

    fn setup_test_context() -> (Storage, HandlerContext) {
        let storage = Storage::open_in_memory().expect("in-memory storage");
        let embedder = create_embedder(&Default::default()).expect("embedder");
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
        (storage, ctx)
    }

    fn insert_embedding(conn: &rusqlite::Connection, memory_id: i64, vector: &[f32]) {
        let bytes: Vec<u8> = vector.iter().flat_map(|f| f.to_le_bytes()).collect();
        conn.execute(
            "INSERT INTO embeddings (memory_id, embedding, model, dimensions) VALUES (?1, ?2, 'test-model', ?3)",
            rusqlite::params![memory_id, bytes, vector.len() as i64],
        )
        .unwrap();
    }

    #[test]
    fn test_procedural_distillation_from_episodic_memories() {
        let (storage, _ctx) = setup_test_context();
        let workspace = "test_procedural";

        // 1. Create episodic task session memories
        let input1 = CreateMemoryInput {
            content: "Session Task: Fixed flaky database connection. Lesson: Always configure busy_timeout to at least 30000ms to avoid locking conflicts.".to_string(),
            memory_type: MemoryType::Episodic,
            workspace: Some(workspace.to_string()),
            tags: vec!["session".to_string(), "database".to_string(), "error".to_string()],
            importance: Some(0.7),
            ..Default::default()
        };
        let input2 = CreateMemoryInput {
            content: "Investigation: Out of memory on large files. Fix: Use stream chunks and take(64MB) to bound decompression buffers.".to_string(),
            memory_type: MemoryType::Episodic,
            workspace: Some(workspace.to_string()),
            tags: vec!["task".to_string(), "memory-leak".to_string()],
            importance: Some(0.75),
            ..Default::default()
        };

        let m1 = storage
            .with_transaction(|conn| create_memory(conn, &input1))
            .unwrap();
        let m2 = storage
            .with_transaction(|conn| create_memory(conn, &input2))
            .unwrap();

        // 2. Run dream consolidation pass
        let config = DreamPipelineConfig {
            enable_procedural_distillation: true,
            enable_deduplication: false,
            enable_graph_optimization: false,
            enable_thematic_digest: true,
            dry_run: false,
            ..Default::default()
        };

        let result = DreamPipeline::run_workspace(&storage, workspace, &config).unwrap();
        assert_eq!(result.episodic_scanned, 2);
        assert_eq!(result.procedural_rules_extracted, 2);
        assert!(result.digest_memory_id.is_some());

        // 3. Verify that distilled procedural memories exist and link back
        let all_memories = storage
            .with_connection(|conn| {
                list_memories(
                    conn,
                    &ListOptions {
                        workspace: Some(workspace.to_string()),
                        include_archived: false,
                        ..Default::default()
                    },
                )
            })
            .unwrap();

        let procedural = all_memories
            .iter()
            .filter(|m| m.memory_type == MemoryType::Procedural)
            .collect::<Vec<_>>();

        assert_eq!(procedural.len(), 2);
        assert!(procedural
            .iter()
            .any(|p| p.summary_of_id == Some(m1.id) && p.content.contains("busy_timeout")));
        assert!(procedural
            .iter()
            .any(|p| p.summary_of_id == Some(m2.id) && p.content.contains("take(64MB)")));
    }

    #[test]
    fn test_procedural_distillation_idempotency_and_unicode() {
        let (storage, _ctx) = setup_test_context();
        let workspace = "test_unicode_idempotent";

        // Create memory with non-ASCII and Turkish dotted I to test char boundary slicing safety
        let input = CreateMemoryInput {
            content: "Görev: İstanbul sunucu hatası çözümü. Lesson: Configure UTF-8 encoding properly for international strings.".to_string(),
            memory_type: MemoryType::Episodic,
            workspace: Some(workspace.to_string()),
            tags: vec!["task".to_string(), "error".to_string()],
            importance: Some(0.8),
            ..Default::default()
        };

        let _m = storage
            .with_transaction(|conn| create_memory(conn, &input))
            .unwrap();

        let config = DreamPipelineConfig {
            enable_procedural_distillation: true,
            enable_deduplication: false,
            enable_graph_optimization: false,
            enable_thematic_digest: false,
            dry_run: false,
            ..Default::default()
        };

        // First pass: extracts 1 rule
        let res1 = DreamPipeline::run_workspace(&storage, workspace, &config).unwrap();
        assert_eq!(res1.procedural_rules_extracted, 1);

        // Second pass: idempotency ensures 0 duplicate rules extracted
        let res2 = DreamPipeline::run_workspace(&storage, workspace, &config).unwrap();
        assert_eq!(res2.procedural_rules_extracted, 0);
    }

    #[test]
    fn test_semantic_deduplication_and_archival() {
        let (storage, _ctx) = setup_test_context();
        let workspace = "test_dedup";

        // 1. Insert two nearly identical memories with matching embeddings
        let input1 = CreateMemoryInput {
            content: "API endpoint /v1/search requires Bearer token authentication in Authorization header.".to_string(),
            workspace: Some(workspace.to_string()),
            importance: Some(0.9),
            ..Default::default()
        };
        let input2 = CreateMemoryInput {
            content: "API endpoint /v1/search needs Bearer token authentication in the Authorization header.".to_string(),
            workspace: Some(workspace.to_string()),
            importance: Some(0.6),
            ..Default::default()
        };

        let m1 = storage
            .with_transaction(|conn| create_memory(conn, &input1))
            .unwrap();
        let m2 = storage
            .with_transaction(|conn| create_memory(conn, &input2))
            .unwrap();

        // Set high-similarity embeddings (e.g. 0.98 cosine similarity)
        let emb1 = vec![1.0, 0.0, 0.0, 0.0];
        let emb2 = vec![0.98, 0.02, 0.0, 0.0];

        storage
            .with_transaction(|conn| {
                insert_embedding(conn, m1.id, &emb1);
                insert_embedding(conn, m2.id, &emb2);
                Ok(())
            })
            .unwrap();

        // 2. Run dream consolidation pass with semantic deduplication
        let config = DreamPipelineConfig {
            semantic_dedup_threshold: 0.90,
            enable_procedural_distillation: false,
            enable_deduplication: true,
            enable_graph_optimization: false,
            enable_thematic_digest: false,
            dry_run: false,
            ..Default::default()
        };

        let result = DreamPipeline::run_workspace(&storage, workspace, &config).unwrap();
        assert_eq!(result.duplicates_found, 1);
        assert_eq!(result.duplicates_archived, 1);

        // 3. Verify that m2 (lower importance) is archived and m1 remains active
        let loaded1 = storage
            .with_connection(|conn| get_memory(conn, m1.id))
            .unwrap();
        let loaded2 = storage
            .with_connection(|conn| get_memory(conn, m2.id))
            .unwrap();

        assert_eq!(loaded1.lifecycle_state, LifecycleState::Active);
        assert_eq!(loaded2.lifecycle_state, LifecycleState::Archived);
    }

    #[test]
    fn test_multi_duplicate_cascade_preserves_highest_importance() {
        let (storage, _ctx) = setup_test_context();
        let workspace = "test_multi_dedup";

        // Insert 3 memories where importance: m1 (0.4) < m2 (0.7) < m3 (0.95)
        let m1 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Redundant cluster memory version A".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.4),
                        ..Default::default()
                    },
                )
            })
            .unwrap();

        let m2 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Redundant cluster memory version B".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.7),
                        ..Default::default()
                    },
                )
            })
            .unwrap();

        let m3 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Redundant cluster memory version C".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.95),
                        ..Default::default()
                    },
                )
            })
            .unwrap();

        let emb = vec![1.0, 0.0, 0.0, 0.0];
        storage
            .with_transaction(|conn| {
                insert_embedding(conn, m1.id, &emb);
                insert_embedding(conn, m2.id, &emb);
                insert_embedding(conn, m3.id, &emb);
                Ok(())
            })
            .unwrap();

        let config = DreamPipelineConfig {
            semantic_dedup_threshold: 0.90,
            enable_deduplication: true,
            enable_procedural_distillation: false,
            enable_graph_optimization: false,
            enable_thematic_digest: false,
            dry_run: false,
            ..Default::default()
        };

        let result = DreamPipeline::run_workspace(&storage, workspace, &config).unwrap();
        assert_eq!(result.duplicates_archived, 2);

        let loaded1 = storage.with_connection(|c| get_memory(c, m1.id)).unwrap();
        let loaded2 = storage.with_connection(|c| get_memory(c, m2.id)).unwrap();
        let loaded3 = storage.with_connection(|c| get_memory(c, m3.id)).unwrap();

        assert_eq!(loaded1.lifecycle_state, LifecycleState::Archived);
        assert_eq!(loaded2.lifecycle_state, LifecycleState::Archived);
        assert_eq!(loaded3.lifecycle_state, LifecycleState::Active);
    }

    #[test]
    fn test_thematic_insights_and_mcp_handlers() {
        let (storage, ctx) = setup_test_context();
        let workspace = "test_mcp_dream";

        let input = CreateMemoryInput {
            content: "Rule: Always enforce tenant isolation on multi-agent queries.".to_string(),
            memory_type: MemoryType::Procedural,
            workspace: Some(workspace.to_string()),
            tags: vec!["security".to_string(), "tenant".to_string()],
            importance: Some(0.8),
            ..Default::default()
        };
        storage
            .with_transaction(|conn| create_memory(conn, &input))
            .unwrap();

        // 1. Trigger dream_run_now via MCP handler
        let run_res = dream_run_now(
            &ctx,
            json!({
                "workspace": workspace,
                "dry_run": false
            }),
        );
        assert_eq!(run_res["status"], "success");

        // 2. Query dream_consolidation_status via MCP handler
        let status_res = dream_consolidation_status(
            &ctx,
            json!({
                "workspace": workspace
            }),
        );
        assert_eq!(status_res["status"], "success");
        assert!(
            status_res["metrics"]["distilled_procedural_rules"]
                .as_i64()
                .unwrap()
                >= 1
        );
        assert!(status_res["metrics"]["thematic_digests"].as_i64().unwrap() >= 1);

        // 3. Query dream_insights via MCP handler
        let insights_res = dream_insights(
            &ctx,
            json!({
                "workspace": workspace
            }),
        );
        assert_eq!(insights_res["status"], "success");
        assert!(!insights_res["insights"]["digests"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(!insights_res["insights"]["procedural_rules"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_semantic_dedup_does_not_compare_embeddings_from_different_models() {
        let (storage, _ctx) = setup_test_context();
        let workspace = "test_model_isolation";

        let m1 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Alpha memory embedded with model A".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.9),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        let m2 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Completely unrelated memory embedded with model B".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.5),
                        ..Default::default()
                    },
                )
            })
            .unwrap();

        let vec_same = [1.0_f32, 0.0, 0.0, 0.0];
        let bytes: Vec<u8> = vec_same.iter().flat_map(|f| f.to_le_bytes()).collect();
        storage
            .with_transaction(|conn| {
                conn.execute(
                    "INSERT INTO embeddings (memory_id, embedding, model, dimensions) VALUES (?1, ?2, 'model-a', 4)",
                    rusqlite::params![m1.id, bytes],
                )?;
                conn.execute(
                    "INSERT INTO embeddings (memory_id, embedding, model, dimensions) VALUES (?1, ?2, 'model-b', 4)",
                    rusqlite::params![m2.id, bytes],
                )?;
                Ok(())
            })
            .unwrap();

        let config = DreamPipelineConfig {
            semantic_dedup_threshold: 0.90,
            enable_procedural_distillation: false,
            enable_deduplication: true,
            enable_graph_optimization: false,
            enable_thematic_digest: false,
            dry_run: false,
            ..Default::default()
        };

        let result = DreamPipeline::run_workspace(&storage, workspace, &config).unwrap();
        assert_eq!(
            result.duplicates_found, 0,
            "embeddings from different models must never be compared"
        );
        assert_eq!(result.duplicates_archived, 0);
        let loaded2 = storage
            .with_connection(|conn| get_memory(conn, m2.id))
            .unwrap();
        assert_eq!(loaded2.lifecycle_state, LifecycleState::Active);
    }

    #[test]
    fn test_dream_pipeline_respects_dream_locks_and_existing_supersedes_edge() {
        let (storage, _ctx) = setup_test_context();
        let workspace = "test_dream_lock_and_supersedes";

        let m1 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Primary architecture decision record".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.9),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        let m2 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Duplicate architecture decision record".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.5),
                        ..Default::default()
                    },
                )
            })
            .unwrap();

        storage
            .with_transaction(|conn| {
                insert_embedding(conn, m1.id, &[1.0, 0.0, 0.0, 0.0]);
                insert_embedding(conn, m2.id, &[0.99, 0.01, 0.0, 0.0]);
                // Pre-existing supersedes edge must not crash semantic dedup.
                conn.execute(
                    "INSERT INTO crossrefs (from_id, to_id, edge_type, score, strength, source)
                     VALUES (?1, ?2, 'supersedes', 0.8, 0.8, 'manual')",
                    rusqlite::params![m1.id, m2.id],
                )?;
                // Hold the global dream advisory lock under another owner.
                let acquired = engram::storage::queries::acquire_dream_lock(
                    conn,
                    "dream_phase_all",
                    "external-holder",
                    300,
                )?;
                assert!(acquired);
                Ok(())
            })
            .unwrap();

        let live_cfg = DreamPipelineConfig {
            semantic_dedup_threshold: 0.90,
            enable_procedural_distillation: false,
            enable_deduplication: true,
            enable_graph_optimization: false,
            enable_thematic_digest: false,
            dry_run: false,
            ..Default::default()
        };

        assert!(
            DreamPipeline::run_workspace(&storage, workspace, &live_cfg).is_err(),
            "DreamPipeline::run_workspace must fail when dream_locks is held by another owner"
        );
        assert!(
            DreamPipeline::run_all(&storage, &live_cfg).is_err(),
            "DreamPipeline::run_all must fail when dream_locks is held by another owner"
        );

        // dry_run remains read-only and succeeds even while the lock is held.
        let dry_cfg = DreamPipelineConfig {
            dry_run: true,
            ..live_cfg.clone()
        };
        let dry_res = DreamPipeline::run_workspace(&storage, workspace, &dry_cfg).unwrap();
        assert_eq!(
            dry_res.duplicates_archived, 0,
            "dry_run must report 0 archived memories"
        );

        // Release lock; live dedup must succeed even with pre-existing supersedes edge.
        storage
            .with_transaction(|conn| {
                engram::storage::queries::release_dream_lock(
                    conn,
                    "dream_phase_all",
                    "external-holder",
                )
            })
            .unwrap();

        let live_res = DreamPipeline::run_workspace(&storage, workspace, &live_cfg)
            .expect("live dedup should upsert existing supersedes crossref cleanly");
        assert_eq!(live_res.duplicates_archived, 1);
    }

    #[test]
    fn test_dream_pipeline_config_and_dream_run_now_default_to_dry_run() {
        assert!(
            DreamPipelineConfig::default().dry_run,
            "ADR #1: DreamPipelineConfig::default() must default to dry_run = true"
        );

        let (storage, ctx) = setup_test_context();
        let workspace = "test_dream_default_dry_run";
        let m1 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Primary architecture decision".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.9),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        let m2 = storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "Near duplicate architecture decision".to_string(),
                        workspace: Some(workspace.to_string()),
                        importance: Some(0.5),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        storage
            .with_transaction(|conn| {
                insert_embedding(conn, m1.id, &[1.0, 0.0, 0.0, 0.0]);
                insert_embedding(conn, m2.id, &[0.99, 0.01, 0.0, 0.0]);
                Ok(())
            })
            .unwrap();

        let resp = dream_run_now(&ctx, serde_json::json!({"workspace": workspace}));
        assert_eq!(resp["status"], "success", "{resp}");
        assert_eq!(resp["dry_run"], serde_json::json!(true), "{resp}");
        let loaded2 = storage
            .with_connection(|conn| get_memory(conn, m2.id))
            .unwrap();
        assert_eq!(
            loaded2.lifecycle_state,
            LifecycleState::Active,
            "default dream_run_now must not mutate memories without dry_run=false"
        );
    }
}
