//! Public MCP handlers for durable memory policy operations.

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::error::{EngramError, Result};
use crate::intelligence::{
    explain_policy_score, extract_features, score_policy, PolicyFeatureInput, PolicyFeatures,
    PolicyScore,
};
use crate::storage::queries::{
    emit_policy_event, get_policy_record, memory_from_row, promote_to_permanent,
    record_contradiction, record_reinforcement, upsert_policy_record, PolicyRecord,
    PolicyRecordInput,
};
use crate::types::{LifecycleState, Memory, MemoryId};

use super::HandlerContext;

const POLICY_REINFORCEMENT_BOOST: f32 = 0.10;
const DECAY_STEP: f32 = 0.05;
const DECAY_CANDIDATE_PREVIEW_LIMIT: i64 = 500;
const MAX_SYNC_DECAY_MEMORIES: i64 = 1_000;

fn optional_bool_param(params: &Value, key: &str) -> std::result::Result<Option<bool>, Value> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(json!({"error": format!("{key} must be a boolean")})),
    }
}

pub fn memory_score(ctx: &HandlerContext, params: Value) -> Value {
    let id = match required_id(&params) {
        Ok(id) => id,
        Err(error) => return error,
    };
    let explicit_persist = match optional_bool_param(&params, "persist") {
        Ok(val) => val,
        Err(error) => return error,
    };
    let dry_run = match optional_bool_param(&params, "dry_run") {
        Ok(val) => val,
        Err(error) => return error,
    };
    if matches!((dry_run, explicit_persist), (Some(dry_run), Some(persist)) if dry_run == persist) {
        return json!({"error": "dry_run and persist conflict; they must be opposites"});
    }
    let persist = explicit_persist
        .or_else(|| dry_run.map(|d| !d))
        .unwrap_or(false);

    let result = if persist {
        ctx.storage.with_transaction(|conn| {
            crate::mcp::workspace_guard::ensure_memory_access(conn, ctx.principal.as_ref(), id)?;
            let (memory, existing_policy, features, score) = score_memory(conn, id)?;
            let policy = upsert_policy_record(conn, policy_input(id, &score))?;
            emit_policy_event(conn, "memory_score", &policy, false);
            Ok(json!({
                "memory_id": id,
                "persisted": true,
                "source": if existing_policy.is_some() { "stored" } else { "heuristic-v1" },
                "memory": memory,
                "policy": policy,
                "components": features,
                "score": score
            }))
        })
    } else {
        ctx.storage.with_connection(|conn| {
            crate::mcp::workspace_guard::ensure_memory_access(conn, ctx.principal.as_ref(), id)?;
            let (memory, existing_policy, features, score) = score_memory(conn, id)?;
            Ok(json!({
                "memory_id": id,
                "persisted": false,
                "source": if existing_policy.is_some() { "stored" } else { "heuristic-v1" },
                "memory": memory,
                "policy": score,
                "components": features
            }))
        })
    };

    result.unwrap_or_else(|e| json!({"error": e.to_string()}))
}

pub fn memory_promote(ctx: &HandlerContext, params: Value) -> Value {
    let id = match required_id(&params) {
        Ok(id) => id,
        Err(error) => return error,
    };
    let canonical_tier = match optional_bool_param(&params, "canonical_tier") {
        Ok(val) => val.unwrap_or(false),
        Err(error) => return error,
    };

    ctx.storage
        .with_transaction(|conn| {
            crate::mcp::workspace_guard::ensure_memory_access(conn, ctx.principal.as_ref(), id)?;
            load_memory_readonly(conn, id)?;
            let policy =
                record_reinforcement(conn, id, POLICY_REINFORCEMENT_BOOST, "memory_promote")?;

            if canonical_tier {
                let canonical_memory = promote_to_permanent(conn, id)?;
                return Ok(json!({
                    "memory_id": id,
                    "canonical_tier": true,
                    "policy": policy,
                    "canonical_memory": canonical_memory
                }));
            }

            Ok(json!({
                "memory_id": id,
                "canonical_tier": false,
                "policy": policy
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

pub fn memory_decay(ctx: &HandlerContext, params: Value) -> Value {
    let dry_run = match optional_bool_param(&params, "dry_run") {
        Ok(val) => val.unwrap_or(true),
        Err(error) => return error,
    };
    let raw_workspace = match params.get("workspace") {
        None | Some(Value::Null) => ctx
            .principal
            .as_ref()
            .filter(|p| crate::mcp::workspace_guard::is_workspace_restricted(p))
            .and_then(|p| p.auth_context().namespace.as_deref())
            .unwrap_or("default"),
        Some(Value::String(ws)) => ws.as_str(),
        Some(_) => return json!({"error": "workspace must be a string"}),
    };
    let workspace = match crate::types::normalize_workspace(raw_workspace) {
        Ok(ws) => ws,
        Err(e) => return json!({"error": format!("Invalid workspace: {e}")}),
    };
    if let Some(ref p) = ctx.principal {
        if let Some(denial) = crate::mcp::permission::permission_denial_for_principal(
            "memory_decay",
            p,
            Some(&workspace),
        ) {
            return denial;
        }
    }

    let result = if dry_run {
        ctx.storage
            .with_connection(|conn| preview_workspace_decay(conn, &workspace))
    } else {
        ctx.storage
            .with_transaction(|conn| apply_workspace_decay(conn, &workspace))
    };

    match result {
        Ok((candidate_count, candidates)) if dry_run => json!({
            "workspace": workspace,
            "dry_run": true,
            "candidate_count": candidate_count,
            "apply_limit": MAX_SYNC_DECAY_MEMORIES,
            "can_apply": candidate_count <= MAX_SYNC_DECAY_MEMORIES,
            "candidates": candidates,
            "concern": "dry-run only; no policy or lifecycle rows mutated"
        }),
        Ok((candidate_count, candidates)) => json!({
            "workspace": workspace,
            "dry_run": false,
            "candidate_count": candidate_count,
            "policy_updates": candidate_count,
            "lifecycle_updates": 0,
            "candidates": candidates,
            "concern": "apply is conservative: only memory_policy scores are updated; use lifecycle_run for lifecycle transitions"
        }),
        Err(e) => json!({"error": e.to_string()}),
    }
}

pub(crate) fn memory_decay_single(ctx: &HandlerContext, params: Value) -> Value {
    let id = match required_id(&params) {
        Ok(id) => id,
        Err(error) => return error,
    };
    let dry_run = match optional_bool_param(&params, "dry_run") {
        Ok(val) => val.unwrap_or(true),
        Err(error) => return error,
    };
    let explicit_ws = match params.get("workspace") {
        None | Some(Value::Null) => None,
        Some(Value::String(ws)) => match crate::types::normalize_workspace(ws) {
            Ok(norm) => Some(norm),
            Err(e) => return json!({"error": format!("Invalid workspace: {e}")}),
        },
        Some(_) => return json!({"error": "workspace must be a string"}),
    };

    if dry_run {
        ctx.storage
            .with_connection(|conn| {
                crate::mcp::workspace_guard::ensure_memory_access(
                    conn,
                    ctx.principal.as_ref(),
                    id,
                )?;
                let (workspace, candidate) = decay_candidate_for_memory(conn, id)?;
                if let Some(ref req_ws) = explicit_ws {
                    if req_ws != &workspace {
                        return Err(EngramError::InvalidInput(format!(
                            "memory {id} belongs to workspace '{workspace}', not '{req_ws}'"
                        )));
                    }
                }
                if let Some(ref p) = ctx.principal {
                    if let Some(denial) = crate::mcp::permission::permission_denial_for_principal(
                        "memory_lifecycle_update",
                        p,
                        Some(&workspace),
                    ) {
                        return Ok(denial);
                    }
                }
                Ok(json!({
                    "memory_id": id,
                    "workspace": workspace,
                    "dry_run": true,
                    "candidate_count": 1,
                    "candidates": [candidate],
                    "concern": "dry-run only; no policy or lifecycle rows mutated"
                }))
            })
            .unwrap_or_else(|e| json!({"error": e.to_string()}))
    } else {
        ctx.storage
            .with_transaction(|conn| {
                crate::mcp::workspace_guard::ensure_memory_access(
                    conn,
                    ctx.principal.as_ref(),
                    id,
                )?;
                let (workspace, candidate) = decay_candidate_for_memory(conn, id)?;
                if let Some(ref req_ws) = explicit_ws {
                    if req_ws != &workspace {
                        return Err(EngramError::InvalidInput(format!(
                            "memory {id} belongs to workspace '{workspace}', not '{req_ws}'"
                        )));
                    }
                }
                if let Some(ref p) = ctx.principal {
                    if let Some(denial) = crate::mcp::permission::permission_denial_for_principal(
                        "memory_lifecycle_update",
                        p,
                        Some(&workspace),
                    ) {
                        return Ok(denial);
                    }
                }
                let policy = upsert_policy_record(
                    conn,
                    PolicyRecordInput {
                        memory_id: candidate.memory_id,
                        salience_score: candidate.new_salience_score,
                        retention_score: candidate.new_retention_score,
                        retrieval_priority: candidate.new_retrieval_priority,
                        policy_version: "heuristic-v1".to_string(),
                        policy_reason: candidate.reason.clone(),
                    },
                )?;
                emit_policy_event(conn, "memory_decay", &policy, false);
                Ok(json!({
                    "memory_id": id,
                    "workspace": workspace,
                    "dry_run": false,
                    "candidate_count": 1,
                    "policy_updates": 1,
                    "lifecycle_updates": 0,
                    "candidates": [candidate],
                    "policy": policy,
                    "concern": "apply is conservative: only memory_policy scores are updated; use lifecycle_run for lifecycle transitions"
                }))
            })
            .unwrap_or_else(|e| json!({"error": e.to_string()}))
    }
}

pub fn memory_explain(ctx: &HandlerContext, params: Value) -> Value {
    let id = match required_id(&params) {
        Ok(id) => id,
        Err(error) => return error,
    };

    ctx.storage
        .with_connection(|conn| {
            crate::mcp::workspace_guard::ensure_memory_access(conn, ctx.principal.as_ref(), id)?;
            let (_memory, stored_policy, features, score) = score_memory(conn, id)?;
            let explanation = explain_policy_score(&features, &score);
            let latest_policy_event_count = policy_event_count(conn, id)?;

            Ok(json!({
                "memory_id": id,
                "policy": stored_policy.unwrap_or_else(|| policy_record_from_score(id, &score)),
                "components": features,
                "reason": format!(
                    "novelty:{} reinforcement:{} contradictions:{}",
                    bucket(features.novelty),
                    reinforcement_count(conn, id)?,
                    contradiction_count(conn, id)?
                ),
                "explanation": explanation,
                "audit": {
                    "latest_policy_event_count": latest_policy_event_count
                }
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

pub fn memory_reconcile_conflict(ctx: &HandlerContext, params: Value) -> Value {
    let id = match required_id(&params) {
        Ok(id) => id,
        Err(error) => return error,
    };
    let reason = match params.get("reason").and_then(|v| v.as_str()) {
        Some(reason) if !reason.trim().is_empty() => reason.trim().to_string(),
        _ => return json!({"error": "reason is required"}),
    };

    ctx.storage
        .with_transaction(|conn| {
            crate::mcp::workspace_guard::ensure_memory_access(conn, ctx.principal.as_ref(), id)?;
            load_memory_readonly(conn, id)?;
            let policy = record_contradiction(conn, id, "memory_reconcile_conflict", &reason)?;
            Ok(json!({
                "memory_id": id,
                "reason": reason,
                "policy": policy,
                "content_mutated": false,
                "deleted": false
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

fn required_id(params: &Value) -> std::result::Result<MemoryId, Value> {
    params
        .get("id")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| json!({"error": "id is required"}))
}

fn score_memory(
    conn: &rusqlite::Connection,
    id: MemoryId,
) -> Result<(Memory, Option<PolicyRecord>, PolicyFeatures, PolicyScore)> {
    let memory = load_memory_readonly(conn, id)?;
    let existing_policy = get_policy_record(conn, id)?;
    let features = extract_features(PolicyFeatureInput {
        memory: &memory,
        existing_policy: existing_policy.as_ref(),
        event: None,
        hybrid_search_score: None,
        session_relevance: None,
    });
    let score = score_policy(&features);
    Ok((memory, existing_policy, features, score))
}

fn policy_input(memory_id: MemoryId, score: &PolicyScore) -> PolicyRecordInput {
    PolicyRecordInput {
        memory_id,
        salience_score: score.salience_score,
        retention_score: score.retention_score,
        retrieval_priority: score.retrieval_priority,
        policy_version: score.policy_version.clone(),
        policy_reason: score.policy_reason.clone(),
    }
}

fn policy_record_from_score(memory_id: MemoryId, score: &PolicyScore) -> PolicyRecord {
    PolicyRecord {
        memory_id,
        salience_score: score.salience_score,
        retention_score: score.retention_score,
        retrieval_priority: score.retrieval_priority,
        last_reinforced_at: None,
        reinforcement_count: 0,
        contradiction_count: 0,
        policy_version: score.policy_version.clone(),
        policy_reason: score.policy_reason.clone(),
        updated_at: String::new(),
    }
}

fn load_memory_readonly(conn: &rusqlite::Connection, id: MemoryId) -> Result<Memory> {
    let mut memory = conn
        .query_row(
            "SELECT id, content, memory_type, importance, access_count,
                    created_at, updated_at, last_accessed_at, owner_id, visibility,
                    version, has_embedding, metadata, scope_type, scope_id, workspace,
                    tier, expires_at, content_hash, event_time, event_duration_seconds,
                    trigger_pattern, procedure_success_count, procedure_failure_count,
                    summary_of_id, lifecycle_state, media_url
             FROM memories
             WHERE id = ?1 AND valid_to IS NULL",
            params![id],
            memory_from_row,
        )
        .optional()?
        .ok_or(EngramError::NotFound(id))?;

    let mut stmt = conn.prepare(
        "SELECT t.name
         FROM tags t
         JOIN memory_tags mt ON t.id = mt.tag_id
         WHERE mt.memory_id = ?1
         ORDER BY t.name",
    )?;
    memory.tags = stmt
        .query_map(params![id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(memory)
}

#[derive(serde::Serialize)]
struct DecayCandidate {
    memory_id: MemoryId,
    current_salience_score: f32,
    current_retention_score: f32,
    current_retrieval_priority: f32,
    new_salience_score: f32,
    new_retention_score: f32,
    new_retrieval_priority: f32,
    lifecycle_state: String,
    lifecycle_target: Option<LifecycleState>,
    reason: String,
}

fn decay_candidate_for_memory(
    conn: &rusqlite::Connection,
    id: MemoryId,
) -> Result<(String, DecayCandidate)> {
    let (memory, stored_policy, _features, score) = score_memory(conn, id)?;
    let current_salience = stored_policy
        .as_ref()
        .map(|p| p.salience_score)
        .unwrap_or(score.salience_score);
    let current_retention = stored_policy
        .as_ref()
        .map(|p| p.retention_score)
        .unwrap_or(score.retention_score);
    let current_priority = stored_policy
        .as_ref()
        .map(|p| p.retrieval_priority)
        .unwrap_or(score.retrieval_priority);

    let new_salience = decay_score(current_salience);
    let new_retention = decay_score(current_retention);
    let new_priority = decay_score(current_priority);
    let lifecycle_target = None;
    let workspace = memory.workspace.clone();

    Ok((
        workspace,
        DecayCandidate {
            memory_id: id,
            current_salience_score: current_salience,
            current_retention_score: current_retention,
            current_retrieval_priority: current_priority,
            new_salience_score: new_salience,
            new_retention_score: new_retention,
            new_retrieval_priority: new_priority,
            lifecycle_state: memory.lifecycle_state.to_string(),
            lifecycle_target,
            reason: format!("memory_decay:{}", score.policy_reason),
        },
    ))
}

fn preview_workspace_decay(
    conn: &rusqlite::Connection,
    workspace: &str,
) -> Result<(i64, Vec<DecayCandidate>)> {
    // Count and sample share the read snapshot; only the sampled rows need scores.
    let mut stmt = conn.prepare(
        "SELECT id, (SELECT COUNT(*) FROM memories WHERE workspace = ?1 AND valid_to IS NULL)
         FROM memories WHERE workspace = ?1 AND valid_to IS NULL
         ORDER BY updated_at ASC, id ASC LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![workspace, DECAY_CANDIDATE_PREVIEW_LIMIT])?;
    let mut count = 0;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next()? {
        if candidates.is_empty() {
            count = row.get(1)?;
        }
        candidates.push(decay_candidate_for_memory(conn, row.get(0)?)?.1);
    }
    Ok((count, candidates))
}

fn apply_workspace_decay(
    conn: &rusqlite::Connection,
    workspace: &str,
) -> Result<(i64, Vec<DecayCandidate>)> {
    // Preflight and updates run inside the same IMMEDIATE transaction. Stop
    // counting as soon as we can refuse an oversized apply, before any writes.
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM (
             SELECT 1 FROM memories WHERE workspace = ?1 AND valid_to IS NULL LIMIT ?2
         )",
        params![workspace, MAX_SYNC_DECAY_MEMORIES + 1],
        |row| row.get(0),
    )?;
    if count > MAX_SYNC_DECAY_MEMORIES {
        return Err(EngramError::InvalidInput(format!(
            "workspace exceeds synchronous decay limit of {MAX_SYNC_DECAY_MEMORIES} eligible memories; no policies were updated"
        )));
    }
    let mut stmt = conn.prepare(
        "SELECT id FROM memories WHERE workspace = ?1 AND valid_to IS NULL
         ORDER BY updated_at ASC, id ASC",
    )?;
    let ids = stmt.query_map(params![workspace], |row| row.get::<_, MemoryId>(0))?;

    // The cursor reads memories, while apply only writes policy and event tables.
    let mut candidates = Vec::new();
    for id in ids {
        let (_, candidate) = decay_candidate_for_memory(conn, id?)?;
        let policy = upsert_policy_record(
            conn,
            PolicyRecordInput {
                memory_id: candidate.memory_id,
                salience_score: candidate.new_salience_score,
                retention_score: candidate.new_retention_score,
                retrieval_priority: candidate.new_retrieval_priority,
                policy_version: "heuristic-v1".to_string(),
                policy_reason: candidate.reason.clone(),
            },
        )?;
        emit_policy_event(conn, "memory_decay", &policy, false);
        if candidates.len() < DECAY_CANDIDATE_PREVIEW_LIMIT as usize {
            candidates.push(candidate);
        }
    }

    Ok((count, candidates))
}

fn decay_score(score: f32) -> f32 {
    if score.is_finite() {
        (score - DECAY_STEP).clamp(0.0, 1.0)
    } else {
        0.5
    }
}

fn policy_event_count(conn: &rusqlite::Connection, id: MemoryId) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*)
         FROM enrichment_events
         WHERE memory_id = ?1 AND event_type IN ('memory_policy', 'memory_policy_conflict')",
        params![id],
        |row| row.get(0),
    )?)
}

fn reinforcement_count(conn: &rusqlite::Connection, id: MemoryId) -> Result<i64> {
    Ok(get_policy_record(conn, id)?
        .map(|policy| policy.reinforcement_count)
        .unwrap_or(0))
}

fn contradiction_count(conn: &rusqlite::Connection, id: MemoryId) -> Result<i64> {
    Ok(get_policy_record(conn, id)?
        .map(|policy| policy.contradiction_count)
        .unwrap_or(0))
}

fn bucket(score: f32) -> &'static str {
    if score >= 0.75 {
        "high"
    } else if score >= 0.35 {
        "medium"
    } else {
        "low"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx() -> super::HandlerContext {
        use crate::embedding::{create_embedder, EmbeddingCache};
        use crate::search::{AdaptiveCacheConfig, FuzzyEngine, SearchConfig, SearchResultCache};
        use crate::storage::Storage;
        use crate::types::EmbeddingConfig;
        use parking_lot::Mutex;
        use std::sync::Arc;

        let storage = Storage::open_in_memory().expect("in-memory storage");
        let embedder = create_embedder(&EmbeddingConfig::default()).expect("tfidf embedder");
        super::HandlerContext {
            storage,
            embedder: embedder.clone(),
            fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
            search_config: SearchConfig::default(),
            realtime: None,
            embedding_cache: Arc::new(EmbeddingCache::default()),
            search_cache: Arc::new(SearchResultCache::new(AdaptiveCacheConfig::default())),
            hnsw_index: Arc::new(parking_lot::RwLock::new(crate::search::HnswIndex::new(
                crate::search::HnswConfig::new(
                    embedder.dimensions(),
                    crate::search::VectorMetric::Cosine,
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

    #[test]
    fn memory_decay_updates_policy_scores_without_lifecycle_transition() {
        use crate::storage::queries::create_memory;
        use crate::types::{CreateMemoryInput, MemoryTier, MemoryType};

        let ctx = test_ctx();
        let memory_id = ctx
            .storage
            .with_transaction(|conn| {
                let memory = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "policy decay lifecycle guard".to_string(),
                        memory_type: MemoryType::Note,
                        workspace: Some("default".to_string()),
                        tier: MemoryTier::Permanent,
                        ..Default::default()
                    },
                )?;
                upsert_policy_record(
                    conn,
                    PolicyRecordInput {
                        memory_id: memory.id,
                        salience_score: 0.30,
                        retention_score: 0.20,
                        retrieval_priority: 0.40,
                        policy_version: "heuristic-test".to_string(),
                        policy_reason: "test low retention".to_string(),
                    },
                )?;
                Ok(memory.id)
            })
            .expect("seed policy memory");

        let result = memory_decay(
            &ctx,
            serde_json::json!({
                "dry_run": false,
                "workspace": "default"
            }),
        );

        assert!(result.get("error").is_none(), "unexpected error: {result}");
        assert_eq!(result["policy_updates"].as_u64(), Some(1), "{result}");
        assert_eq!(result["lifecycle_updates"].as_u64(), Some(0), "{result}");

        let (lifecycle_state, policy) = ctx
            .storage
            .with_connection(|conn| {
                let lifecycle_state: String = conn.query_row(
                    "SELECT lifecycle_state FROM memories WHERE id = ?1",
                    params![memory_id],
                    |row| row.get(0),
                )?;
                let policy = get_policy_record(conn, memory_id)?.expect("policy record");
                Ok((lifecycle_state, policy))
            })
            .expect("query policy and lifecycle");

        assert_eq!(lifecycle_state, "active");
        assert!(
            policy.retention_score < 0.20,
            "retention score should decay, got {}",
            policy.retention_score
        );
    }

    #[test]
    fn memory_decay_rejects_oversized_apply_without_writing_policy_or_events() {
        let ctx = test_ctx();
        let first = ctx
            .storage
            .with_transaction(|conn| {
                conn.execute_batch(
                    "WITH RECURSIVE numbers(n) AS (
                         VALUES (1) UNION ALL SELECT n + 1 FROM numbers WHERE n < 1000
                     )
                     INSERT INTO memories (content, memory_type, workspace)
                     SELECT 'decay memory ' || n, 'note', 'default' FROM numbers",
                )?;
                Ok(conn.query_row("SELECT MIN(id) FROM memories", [], |row| {
                    row.get::<_, i64>(0)
                })?)
            })
            .expect("seed exactly the synchronous decay limit");
        let apply = || memory_decay(&ctx, json!({"workspace": "default", "dry_run": false}));
        let preview_at_limit = memory_decay(&ctx, json!({"workspace": "default"}));
        assert_eq!(preview_at_limit["can_apply"], true);
        let at_limit = apply();
        assert_eq!(at_limit["policy_updates"], 1000);
        assert_eq!(at_limit["candidates"].as_array().unwrap().len(), 500);

        let extra = ctx
            .storage
            .with_transaction(|conn| {
                conn.execute(
                    "INSERT INTO memories (content, memory_type, workspace)
                     VALUES ('extra decay memory', 'note', 'default')",
                    [],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .expect("seed one memory above the limit");
        let inspect = |id| {
            let response = memory_explain(&ctx, json!({"id": id}));
            assert!(response.get("error").is_none(), "{response}");
            (response["policy"].clone(), response["audit"].clone())
        };
        let first_before = inspect(first);
        let extra_before = inspect(extra);

        let rejected = apply();
        assert!(
            rejected["error"]
                .as_str()
                .is_some_and(|error| error.contains("synchronous decay limit of 1000")),
            "expected an explicit refusal instead of updating the workspace"
        );
        assert_eq!(inspect(first), first_before);
        assert_eq!(inspect(extra), extra_before);

        let preview = memory_decay(&ctx, json!({"workspace": "default"}));
        assert_eq!(preview["candidate_count"], 1001);
        assert_eq!(preview["apply_limit"], 1000);
        assert_eq!(preview["can_apply"], false);
        assert_eq!(preview["candidates"].as_array().unwrap().len(), 500);
        assert_eq!(inspect(first), first_before);
        assert_eq!(inspect(extra), extra_before);
    }
}
