//! Autonomous agent tool handlers.
//!
//! Provides MCP tools for conflict detection, coactivation reporting,
//! triplet queries, proactive suggestions, memory gardening, and
//! the autonomous agent lifecycle (tick-based).

use serde_json::{json, Value};

use super::HandlerContext;

// ── memory_detect_conflicts ───────────────────────────────────────────────────

/// Detect conflicts in the knowledge graph.
pub fn memory_detect_conflicts(ctx: &HandlerContext, params: Value) -> Value {
    use crate::graph::conflicts::{ConflictDetector, ConflictResolver};

    let save = params
        .get("save")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    ctx.storage
        .with_connection(|conn| {
            let mut conflicts = ConflictDetector::detect_all(conn)?;
            let count = conflicts.len();

            if save {
                for conflict in &mut conflicts {
                    conflict.id = ConflictResolver::save_conflict(conn, conflict)?;
                }
            }

            Ok(json!({
                "conflicts": conflicts,
                "count": count,
                "saved": save,
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// ── memory_resolve_conflict ───────────────────────────────────────────────────

/// Resolve a saved graph conflict by ID and strategy.
pub fn memory_resolve_conflict(ctx: &HandlerContext, params: Value) -> Value {
    use crate::graph::conflicts::{ConflictResolver, ResolutionStrategy};

    let conflict_id = match params.get("conflict_id").and_then(|v| v.as_i64()) {
        Some(id) => id,
        None => return json!({"error": "conflict_id is required"}),
    };
    let (strategy_str, strategy) = match params.get("strategy") {
        None | Some(Value::Null) => ("keep_newer", ResolutionStrategy::KeepNewer),
        Some(Value::String(s)) => match s.as_str() {
            "keep_newer" => ("keep_newer", ResolutionStrategy::KeepNewer),
            "keep_higher_confidence" => (
                "keep_higher_confidence",
                ResolutionStrategy::KeepHigherConfidence,
            ),
            "merge" => ("merge", ResolutionStrategy::Merge),
            "manual" => ("manual", ResolutionStrategy::Manual),
            other => {
                return json!({
                    "error": format!(
                        "unknown conflict resolution strategy '{other}'; expected one of: keep_newer, keep_higher_confidence, merge, manual"
                    )
                });
            }
        },
        Some(_) => {
            return json!({
                "error": "invalid strategy parameter: expected a string (one of: keep_newer, keep_higher_confidence, merge, manual)"
            });
        }
    };

    ctx.storage
        .with_connection(|conn| {
            let result = ConflictResolver::resolve(conn, conflict_id, strategy)?;
            Ok(json!({
                "conflict_id": result.conflict_id,
                "strategy": strategy_str,
                "edges_removed": result.edges_removed,
                "edges_kept": result.edges_kept,
                "status": "resolved",
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// ── memory_coactivation_report ────────────────────────────────────────────────

/// Get coactivation graph statistics.
pub fn memory_coactivation_report(ctx: &HandlerContext, _params: Value) -> Value {
    use crate::graph::coactivation::CoactivationTracker;

    let tracker = CoactivationTracker::new();

    ctx.storage
        .with_connection(|conn| {
            let report = tracker.report(conn)?;
            Ok(json!({
                "total_edges": report.total_edges,
                "avg_strength": report.avg_strength,
                "strongest_pairs": report.strongest_pairs,
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// ── memory_query_triplets ─────────────────────────────────────────────────────

/// SPARQL-like pattern query over the facts table.
pub fn memory_query_triplets(ctx: &HandlerContext, params: Value) -> Value {
    use crate::graph::triplets::{TripletMatcher, TripletPattern};

    let subject = params
        .get("subject")
        .and_then(|v| v.as_str())
        .map(String::from);
    let predicate = params
        .get("predicate")
        .and_then(|v| v.as_str())
        .map(String::from);
    let object = params
        .get("object")
        .and_then(|v| v.as_str())
        .map(String::from);

    let pattern = TripletPattern {
        subject,
        predicate,
        object,
    };

    ctx.storage
        .with_connection(|conn| {
            let facts = TripletMatcher::match_pattern(conn, &pattern)?;
            Ok(json!({
                "facts": facts,
                "count": facts.len(),
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// ── memory_knowledge_stats ────────────────────────────────────────────────────

/// Aggregate statistics about the knowledge base (facts table).
pub fn memory_knowledge_stats(ctx: &HandlerContext, _params: Value) -> Value {
    use crate::graph::triplets::TripletMatcher;

    ctx.storage
        .with_connection(|conn| {
            let stats = TripletMatcher::knowledge_stats(conn)?;
            Ok(json!({
                "total_facts": stats.total_facts,
                "unique_subjects": stats.unique_subjects,
                "unique_predicates": stats.unique_predicates,
                "unique_objects": stats.unique_objects,
                "top_predicates": stats.top_predicates,
                "top_subjects": stats.top_subjects,
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// ── memory_suggest_acquisitions ───────────────────────────────────────────────

/// Suggest new memories to create based on knowledge gap analysis.
pub fn memory_suggest_acquisitions(ctx: &HandlerContext, params: Value) -> Value {
    use crate::intelligence::proactive::GapDetector;

    let workspace = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("default");
    let limit: usize = params
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(10);

    let detector = GapDetector::new();

    ctx.storage
        .with_connection(|conn| {
            let suggestions = detector.suggest_acquisitions(conn, workspace, limit)?;
            Ok(json!({
                "workspace": workspace,
                "suggestions": suggestions,
                "count": suggestions.len(),
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// ── memory_garden ─────────────────────────────────────────────────────────────

pub(super) fn refresh_garden_vectors(ctx: &HandlerContext, ids: &[i64]) {
    if ctx.search_config.hnsw_enabled {
        crate::search::hnsw_sync::refresh_hnsw_ids_logged(
            &ctx.storage,
            &ctx.hnsw_index,
            ctx.embedder.model_name(),
            ids,
        );
    } else {
        // Disabled means no new publications, not that the graph is empty.
        super::memory_crud::drop_from_vector_index(ctx, ids);
    }
}

/// Run full garden maintenance on a workspace.
pub fn memory_garden(ctx: &HandlerContext, params: Value) -> Value {
    use crate::intelligence::gardening::{GardenAction, GardenConfig, MemoryGardener};
    use crate::storage::enrichment_events::{emit_best_effort, EnrichmentEvent};

    let workspace = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("default");

    let dry_run = params
        .get("dry_run")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let config = GardenConfig {
        dry_run,
        ..GardenConfig::default()
    };

    let garden_result = MemoryGardener::new(config).garden_in_storage(&ctx.storage, workspace);

    match garden_result {
        Ok(report) => {
            if !dry_run {
                let mut stale_ids = Vec::new();
                let mut deleted = false;
                for action in &report.actions {
                    match action {
                        GardenAction::Prune { memory_id, .. } => {
                            stale_ids.push(*memory_id);
                            deleted = true;
                        }
                        GardenAction::Merge { source_ids, .. } => {
                            // The survivor's old vector is stale too.
                            stale_ids.extend_from_slice(source_ids);
                            deleted = true;
                        }
                        GardenAction::Compress { memory_id } => stale_ids.push(*memory_id),
                        _ => {}
                    }
                }
                if !stale_ids.is_empty() {
                    refresh_garden_vectors(ctx, &stale_ids);
                }
                if deleted {
                    // ON DELETE SET NULL also changes summaries outside the garden's
                    // workspace. The action list only names the deleted sources.
                    ctx.search_cache.invalidate_all();
                } else if !report.actions.is_empty() {
                    ctx.search_cache.invalidate_for_workspace(Some(workspace));
                }
                // Emit SUCCESS event in a separate connection, outside the now-committed transaction.
                let operation_id = uuid::Uuid::new_v4().to_string();
                ctx.storage
                    .with_connection(|conn| {
                        emit_best_effort(
                            conn,
                            &EnrichmentEvent {
                                operation_id: &operation_id,
                                event_type: "garden",
                                memory_id: None,
                                version_id: None,
                                triggered_by: "memory_garden",
                                agent_id: None,
                                workspace: Some(workspace),
                                params: serde_json::json!({"dry_run": false}),
                                outcome: serde_json::json!({
                                    "memories_pruned": report.memories_pruned,
                                    "memories_merged": report.memories_merged,
                                    "memories_archived": report.memories_archived,
                                    "memories_compressed": report.memories_compressed,
                                    "tokens_freed": report.tokens_freed,
                                }),
                                status: "completed",
                                dry_run: false,
                            },
                        );
                        Ok::<_, crate::error::EngramError>(())
                    })
                    .ok();
            }
            json!({
                "workspace": workspace,
                "dry_run": dry_run,
                "memories_pruned": report.memories_pruned,
                "memories_merged": report.memories_merged,
                "memories_archived": report.memories_archived,
                "memories_compressed": report.memories_compressed,
                "tokens_freed": report.tokens_freed,
                "actions": report.actions,
            })
        }
        Err(e) => {
            let err_str = e.to_string();
            if !dry_run {
                // Emit FAILURE event in a separate connection (transaction already rolled back).
                let op_id = uuid::Uuid::new_v4().to_string();
                ctx.storage
                    .with_connection(|conn| {
                        emit_best_effort(
                            conn,
                            &EnrichmentEvent {
                                operation_id: &op_id,
                                event_type: "garden",
                                memory_id: None,
                                version_id: None,
                                triggered_by: "memory_garden",
                                agent_id: None,
                                workspace: Some(workspace),
                                params: serde_json::json!({"dry_run": false}),
                                outcome: serde_json::json!({"error": &err_str}),
                                status: "failed",
                                dry_run: false,
                            },
                        );
                        Ok::<_, crate::error::EngramError>(())
                    })
                    .ok();
            }
            json!({"error": err_str})
        }
    }
}

// ── memory_garden_preview ─────────────────────────────────────────────────────

/// Dry-run garden maintenance — no changes made.
pub fn memory_garden_preview(ctx: &HandlerContext, params: Value) -> Value {
    use crate::intelligence::gardening::{GardenConfig, MemoryGardener};

    let workspace = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("default");

    let config = GardenConfig {
        dry_run: true,
        ..GardenConfig::default()
    };

    MemoryGardener::new(config)
        .garden_in_storage(&ctx.storage, workspace)
        .map(|report| {
            json!({
                "workspace": workspace,
                "dry_run": true,
                "memories_would_prune": report.memories_pruned,
                "memories_would_merge": report.memories_merged,
                "memories_would_archive": report.memories_archived,
                "memories_would_compress": report.memories_compressed,
                "tokens_would_free": report.tokens_freed,
                "actions": report.actions,
            })
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

// ── memory_agent_start ────────────────────────────────────────────────────────

/// Create and start a memory agent configuration (returns config for use with tick).
pub fn memory_agent_start(_ctx: &HandlerContext, params: Value) -> Value {
    use crate::intelligence::agent_loop::AgentConfig;

    let workspace = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("default");
    let interval_secs: u64 = params
        .get("interval_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(300);

    let config = AgentConfig {
        workspace: workspace.to_string(),
        check_interval_secs: interval_secs,
        ..AgentConfig::default()
    };

    json!({
        "status": "configured",
        "workspace": workspace,
        "check_interval_secs": config.check_interval_secs,
        "garden_interval_secs": config.garden_interval_secs,
        "max_actions_per_cycle": config.max_actions_per_cycle,
        "note": "Use memory_agent_tick to run a cycle",
    })
}

// ── memory_agent_stop ─────────────────────────────────────────────────────────

/// Stop a memory agent (no-op for stateless tick-based agents).
pub fn memory_agent_stop(_ctx: &HandlerContext, params: Value) -> Value {
    let workspace = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("default");

    json!({
        "status": "stopped",
        "workspace": workspace,
        "note": "Tick-based agent — no background thread to stop",
    })
}

// ── memory_agent_status ───────────────────────────────────────────────────────

/// Return agent status information.
///
/// `total_memories` is global for the local owner and for principals that may
/// read every workspace. A restricted principal gets the count of the requested
/// workspace only, and no count at all when that workspace is not readable.
pub fn memory_agent_status(ctx: &HandlerContext, params: Value) -> Value {
    let workspace = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("default");

    let count = ctx
        .storage
        .with_connection(|conn| match ctx.principal.as_ref() {
            Some(principal) if !crate::mcp::permission::allows_all_workspaces(principal) => {
                readable_workspace_count(conn, principal, workspace)
            }
            _ => crate::storage::queries::get_stats(conn).map(|stats| Some(stats.total_memories)),
        });

    match count {
        Ok(total_memories) => {
            let mut status = json!({
                "workspace": workspace,
                "agent_model": "tick-based",
                "status": "idle",
            });
            if let (Some(total), Some(map)) = (total_memories, status.as_object_mut()) {
                map.insert("total_memories".to_string(), json!(total));
            }
            status
        }
        Err(e) => json!({"error": e.to_string()}),
    }
}

/// Active memories in `workspace`, or `None` when the principal may not read it.
fn readable_workspace_count(
    conn: &rusqlite::Connection,
    principal: &crate::auth::TransportPrincipal,
    workspace: &str,
) -> crate::error::Result<Option<i64>> {
    let Ok(normalized) = crate::types::normalize_workspace(workspace) else {
        return Ok(None);
    };
    if !principal.allows_workspace(Some(&normalized)) {
        return Ok(None);
    }
    let count = conn.query_row(
        "SELECT COUNT(*) FROM memories WHERE workspace = ?1 AND valid_to IS NULL",
        [&normalized],
        |row| row.get(0),
    )?;
    Ok(Some(count))
}

// ── memory_agent_metrics ──────────────────────────────────────────────────────

/// Run one agent cycle and return the decided actions.
pub fn memory_agent_metrics(ctx: &HandlerContext, params: Value) -> Value {
    use crate::intelligence::agent_loop::{AgentConfig, MemoryAgent};

    let workspace = params
        .get("workspace")
        .and_then(|v| v.as_str())
        .unwrap_or("default");
    let max_actions: usize = params
        .get("max_actions")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(10);

    let config = AgentConfig {
        workspace: workspace.to_string(),
        max_actions_per_cycle: max_actions,
        ..AgentConfig::default()
    };

    let mut agent = MemoryAgent::new(config);
    agent.start();

    ctx.storage
        .with_connection(|conn| {
            let cycle = agent.tick(conn)?;
            let metrics = agent.metrics();
            Ok(json!({
                "workspace": workspace,
                "cycle_number": cycle.cycle_number,
                "duration_ms": cycle.duration_ms,
                "actions": cycle.actions,
                "metrics": {
                    "cycles": metrics.cycles,
                    "total_actions": metrics.total_actions,
                    "memories_pruned": metrics.memories_pruned,
                    "memories_merged": metrics.memories_merged,
                    "memories_archived": metrics.memories_archived,
                    "suggestions_made": metrics.suggestions_made,
                    "uptime_secs": metrics.uptime_secs,
                },
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::handlers::HandlerContext;
    use crate::storage::Storage;
    use std::sync::Arc;

    fn test_ctx() -> HandlerContext {
        let storage = Storage::open_in_memory().expect("open in-memory storage");
        HandlerContext {
            storage,
            embedder: Arc::new(crate::embedding::TfIdfEmbedder::new(128)),
            fuzzy_engine: Arc::new(parking_lot::Mutex::new(crate::search::FuzzyEngine::new())),
            search_config: crate::search::SearchConfig::default(),
            realtime: None,
            embedding_cache: Arc::new(crate::embedding::EmbeddingCache::default()),
            search_cache: Arc::new(crate::search::SearchResultCache::new(
                crate::search::AdaptiveCacheConfig::default(),
            )),
            hnsw_index: Arc::new(parking_lot::RwLock::new(crate::search::HnswIndex::new(
                crate::search::HnswConfig::new(128, crate::search::VectorMetric::Cosine),
            ))),
            #[cfg(feature = "meilisearch")]
            meili: None,
            #[cfg(feature = "meilisearch")]
            meili_indexer: None,
            #[cfg(feature = "meilisearch")]
            meili_sync_interval: 300,
            #[cfg(feature = "langfuse")]
            langfuse_runtime: Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("langfuse runtime"),
            ),
            progress_reporter: None,
            principal: None,
        }
    }

    #[test]
    fn garden_drops_cached_summary_references_in_other_workspaces() {
        use crate::mcp::handlers::search::memory_search;
        use crate::storage::create_memory;
        use crate::types::{CreateMemoryInput, MemoryType};

        let ctx = test_ctx();
        let (source, summary) = ctx
            .storage
            .with_transaction(|conn| {
                let source = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "garden source".into(),
                        memory_type: MemoryType::Note,
                        importance: Some(0.01),
                        tier: crate::types::MemoryTier::Daily,
                        ttl_seconds: Some(86_400),
                        ..Default::default()
                    },
                )?;
                let summary = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "siblinggarden summary".into(),
                        memory_type: MemoryType::Summary,
                        workspace: Some("sibling".into()),
                        summary_of_id: Some(source.id),
                        ..Default::default()
                    },
                )?;
                Ok((source.id, summary.id))
            })
            .unwrap();
        let lookup = |skip_cache| {
            let hits = memory_search(
                &ctx,
                json!({"workspace":"sibling", "query":"siblinggarden", "strategy":"keyword",
                       "rerank":false, "skip_cache":skip_cache}),
            );
            assert_eq!(hits[0]["memory"]["id"], summary, "{hits}");
            hits[0]["memory"]["summary_of_id"].clone()
        };
        assert_eq!(lookup(false), source);
        assert_eq!(lookup(false), source);
        let result = memory_garden(&ctx, json!({"workspace":"default", "dry_run": false}));
        assert_eq!(result["memories_pruned"], 1, "{result}");
        assert_eq!(lookup(false), Value::Null);
        assert_eq!(lookup(true), Value::Null);
    }

    #[test]
    fn garden_deletion_empties_the_search_cache_but_keeps_rejections() {
        use crate::search::CacheFilterParams;
        use crate::storage::create_memory;
        use crate::types::{CreateMemoryInput, MemoryType};

        let ctx = test_ctx();
        let pruned = ctx
            .storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "garden source".into(),
                        memory_type: MemoryType::Note,
                        importance: Some(0.01),
                        tier: crate::types::MemoryTier::Daily,
                        ttl_seconds: Some(86_400),
                        ..Default::default()
                    },
                )
            })
            .unwrap()
            .id;

        // Invalidating only the garden's workspace would keep this listing.
        let filters = CacheFilterParams {
            workspace: Some("sibling".into()),
            ..Default::default()
        };
        let embedding = [1.0_f32, 0.0];
        let cache = &ctx.search_cache;
        let put_a = || cache.put("a", Some(embedding.to_vec()), filters.clone(), Vec::new());
        let adopts = |query| {
            cache
                .adopt_semantic(query, &embedding, &filters, 1)
                .is_some()
        };
        put_a();
        assert!(adopts("b"));
        cache.record_feedback("b", &filters, false);
        assert!(!adopts("b"));
        assert_eq!(cache.stats().entries, 1, "only the listing of `a` is left");

        let result = memory_garden(&ctx, json!({"workspace":"default", "dry_run": false}));
        assert_eq!(result["memories_pruned"], 1, "{result}");
        let remaining: i64 = ctx
            .storage
            .with_connection(|conn| {
                let sql = "SELECT COUNT(*) FROM memories WHERE id = ?1";
                Ok(conn.query_row(sql, [pruned], |row| row.get(0))?)
            })
            .unwrap();
        assert_eq!(remaining, 0);
        assert_eq!(cache.stats().entries, 0);

        put_a();
        assert!(!adopts("b"), "the rejection must survive the garden");
        assert!(adopts("c"), "the new listing is adoptable by other queries");
    }

    #[test]
    fn test_memory_garden_emits_enrichment_event() {
        let ctx = test_ctx();
        let result = memory_garden(&ctx, json!({"workspace": "default", "dry_run": false}));
        // The call should succeed (no error key)
        assert!(
            result.get("error").is_none(),
            "memory_garden returned error: {result}"
        );
        // Verify one enrichment_events row was written
        let count: i64 = ctx
            .storage
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM enrichment_events \
                     WHERE event_type='garden' AND triggered_by='memory_garden'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .expect("query enrichment_events");
        assert_eq!(count, 1, "expected 1 garden event, got {count}");
    }

    #[test]
    fn memory_resolve_conflict_rejects_unknown_and_non_string_strategy() {
        let ctx = test_ctx();

        for (label, params) in [
            (
                "unknown string",
                json!({"conflict_id": 1, "strategy": "drop_everything"}),
            ),
            ("non-string", json!({"conflict_id": 1, "strategy": 42})),
        ] {
            let res = memory_resolve_conflict(&ctx, params);
            let err = res
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            assert!(
                err.to_lowercase().contains("strategy"),
                "{label}: expected explicit strategy validation error, got {res}"
            );
        }
    }

    #[test]
    fn memory_detect_conflicts_save_populates_persisted_conflict_ids() {
        use crate::storage::create_memory;
        use crate::types::CreateMemoryInput;

        let ctx = test_ctx();
        ctx.storage
            .with_transaction(|conn| {
                let m1 = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "conflict source".into(),
                        ..Default::default()
                    },
                )?
                .id;
                let m2 = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "conflict target".into(),
                        ..Default::default()
                    },
                )?
                .id;
                conn.execute(
                    "INSERT INTO crossrefs (from_id, to_id, edge_type, score, confidence, strength)
                     VALUES (?1, ?2, 'supports', 0.9, 0.9, 0.9)",
                    rusqlite::params![m1, m2],
                )?;
                conn.execute(
                    "INSERT INTO crossrefs (from_id, to_id, edge_type, score, confidence, strength)
                     VALUES (?1, ?2, 'contradicts', 0.5, 0.5, 0.5)",
                    rusqlite::params![m1, m2],
                )?;
                Ok(())
            })
            .unwrap();

        let resp = memory_detect_conflicts(&ctx, json!({"save": true}));
        let conflicts = resp["conflicts"].as_array().expect("conflicts array");
        assert!(
            !conflicts.is_empty(),
            "expected detected contradiction on real migrated DB: {resp}"
        );
        assert!(
            conflicts[0]["id"].as_i64().unwrap_or(0) > 0,
            "saved conflict must carry persisted positive id: {resp}"
        );
    }

    #[test]
    fn memory_garden_defaults_to_dry_run_without_writes() {
        use crate::storage::create_memory;
        use crate::types::{CreateMemoryInput, MemoryTier};

        let ctx = test_ctx();
        let daily_id = ctx
            .storage
            .with_transaction(|conn| {
                Ok(create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "ephemeral daily note".into(),
                        importance: Some(0.05),
                        tier: MemoryTier::Daily,
                        ttl_seconds: Some(86_400),
                        ..Default::default()
                    },
                )?
                .id)
            })
            .unwrap();

        let res = memory_garden(&ctx, json!({"workspace": "default"}));
        assert_eq!(
            res["dry_run"],
            json!(true),
            "ADR #1: memory_garden must default to dry_run=true: {res}"
        );
        assert_eq!(res["memories_pruned"], json!(1), "{res}");

        let still_exists: i64 = ctx
            .storage
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM memories WHERE id = ?1",
                    rusqlite::params![daily_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(still_exists, 1, "default dry_run=true must not delete rows");

        let events_written: i64 = ctx
            .storage
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM enrichment_events WHERE event_type='garden'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            events_written, 0,
            "default dry_run=true must not write enrichment_events"
        );
    }
}
