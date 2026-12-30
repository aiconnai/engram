//! Memory creation tools (create, seed, daily, episodic, procedural, section, batch-create).
use rusqlite::params;
use serde_json::{json, Value};

use super::super::HandlerContext;
use crate::embedding::{enqueue_embedding_job, get_embedding, persist_computed_embedding};
use crate::error::{EngramError, Result};
use crate::mcp::error::ToolError;
use crate::mcp::progress::ProgressReporterExt;
use crate::realtime::RealtimeEvent;
use crate::storage::enrichment_events::{emit_best_effort, EnrichmentEvent};
use crate::storage::queries::*;
use crate::types::*;

/// Mirror a persisted embedding into the in-memory vector index. HNSW is
/// opt-in (`SearchConfig::hnsw_enabled`): when disabled, semantic search uses
/// the exact SQLite scan and the index must not be built, so this is a no-op.
pub(super) fn index_embedding(ctx: &HandlerContext, memory_id: i64) {
    if ctx.search_config.hnsw_enabled {
        crate::search::hnsw_sync::refresh_hnsw_ids_logged(
            &ctx.storage,
            &ctx.hnsw_index,
            ctx.embedder.model_name(),
            &[memory_id],
        );
    }
}

/// Compute and persist the embedding of a just-committed memory (the
/// `defer_embedding = false` path).
///
/// The provider call runs outside any transaction. The embedding row, the
/// `has_embedding` flag and the completion of the memory's queue job (enqueued
/// by `create_memory` for non-deferred inputs) commit in one transaction, and
/// the vector index is only updated once that commit succeeded. If the provider
/// or the local write fails, the memory stays durable with an explicit
/// `pending` job: health reports the backlog and the background drain converges
/// it. Failures are logged, not returned, to keep the create response unchanged.
fn embed_after_commit(ctx: &HandlerContext, memory: &Memory) {
    crate::observability::record_provider_call(crate::observability::ProviderCall::Embedding);
    let embedding = match ctx.embedder.embed(&memory.content) {
        Ok(embedding) => embedding,
        Err(e) => {
            crate::observability::record_provider_failure(
                crate::observability::ProviderCall::Embedding,
                &e,
            );
            tracing::warn!(
                memory_id = memory.id,
                error = %crate::observability::redact::redacted(&e),
                "Immediate embedding failed; memory left with a pending embedding job"
            );
            return;
        }
    };
    let model = ctx.embedder.model_name();
    match ctx.storage.with_transaction(|conn| {
        persist_computed_embedding(conn, memory.id, &memory.content, &embedding, model)
    }) {
        Ok(true) => index_embedding(ctx, memory.id),
        Ok(false) => tracing::warn!(
            memory_id = memory.id,
            "Immediate embedding not persisted (memory changed or job already settled); \
             the queue job, if any, owns it"
        ),
        Err(e) => tracing::error!(
            memory_id = memory.id,
            error = %crate::observability::redact::redacted(&e),
            "Persisting immediate embedding failed; memory left with a pending embedding job"
        ),
    }
}

/// Evict obsolete hits and report whether workspace-wide invalidation is needed.
/// A different SQLite open may have already embedded the memory, or replaced
/// its vector, without updating this graph. Never queue or compute an embedding.
fn recover_dedup_embedding(ctx: &HandlerContext, memory: &Memory) -> bool {
    if ctx
        .principal
        .as_ref()
        .is_some_and(|principal| !principal.allows_workspace(Some(memory.workspace.as_str())))
    {
        return false;
    }
    let repaired = ctx.storage.with_connection(|conn| {
        let snapshot = conn.unchecked_transaction()?;
        // Use a fresh, coherent snapshot after the dedup transaction. An
        // embedding row can outlive its content while a new job is pending.
        let live: bool = snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM memories
              WHERE id = ? AND content = ? AND workspace = ?
                AND scope_type = ? AND scope_id IS ?
                AND has_embedding = 1 AND valid_to IS NULL
                AND EXISTS (SELECT 1 FROM embeddings e WHERE e.memory_id = memories.id
                            AND e.model = ? AND e.dimensions = ?)
                AND (expires_at IS NULL OR expires_at > ?))",
            params![
                memory.id,
                memory.content,
                memory.workspace,
                memory.scope.scope_type(),
                memory.scope.scope_id(),
                ctx.embedder.model_name(),
                ctx.embedder.dimensions(),
                chrono::Utc::now().to_rfc3339(),
            ],
            |row| row.get(0),
        )?;
        if !live {
            snapshot.commit()?;
            // A peer may have rewritten the content or changed vector spaces.
            // Discard hits for this ID even without a graph delta. Preserve
            // cached misses while a deferred job is still pending.
            ctx.search_cache.invalidate_for_memory(memory.id);
            return Ok(false);
        }
        // A peer can complete the job without notifying our linear search
        // cache. No graph delta exists to signal that a cached miss is stale.
        if !ctx.search_config.hnsw_enabled {
            snapshot.commit()?;
            return Ok(true);
        }
        let embedding = get_embedding(&snapshot, memory.id)?;
        snapshot.commit()?;
        // Keep the connection lock through publication so a writer using the
        // same Storage cannot invalidate the row between read and mirror.
        Ok(embedding.is_some_and(|embedding| {
            ctx.hnsw_index
                .write()
                .insert_if_changed(memory.id, &embedding)
        }))
    });
    match repaired {
        Ok(changed) => changed,
        Err(e) => {
            tracing::warn!(
                memory_id = memory.id,
                error = %crate::observability::redact::redacted(&e),
                "Could not recover persisted embedding for the local vector index"
            );
            // An unavailable snapshot cannot establish cache freshness.
            true
        }
    }
}

/// Never infer a target's grant from caller-supplied metadata. Keep the
/// transport identity (or stdio agent) and check the authoritative column.
/// Runs before the target's ID or content can be returned or merged.
fn authorize_duplicate(
    conn: &rusqlite::Connection,
    ctx: &HandlerContext,
    agent: Option<&str>,
    memory: &Memory,
) -> Result<()> {
    let principal = ctx.principal.as_ref();
    if principal.is_some_and(|p| !p.allows_workspace(Some(&memory.workspace))) {
        return Err(EngramError::Unauthorized(
            "Duplicate target not authorized".into(),
        ));
    }
    let Some(agent) = agent else {
        // Stdio callers without an agent own their store and administrators
        // bypass grants; a stored token without its own identity has none.
        if principal.is_some_and(crate::mcp::permission::requires_agent_identity) {
            return Err(EngramError::Unauthorized(
                "Duplicate target not authorized".into(),
            ));
        }
        return Ok(());
    };
    let path: String = conn.query_row(
        "SELECT scope_path FROM memories WHERE id=? AND workspace=? AND valid_to IS NULL",
        params![memory.id, memory.workspace],
        |row| row.get(0),
    )?;
    let target = json!({"agent_id":agent,"scope_path":path});
    if path.trim().is_empty()
        || crate::mcp::permission::check_scope_authorization(
            conn,
            "memory_create",
            &target,
            principal,
        )
        .is_some()
    {
        return Err(EngramError::Unauthorized(
            "Duplicate target not authorized".into(),
        ));
    }
    Ok(())
}

/// Persist the dedup decision and its local side effects together. No provider
/// call or process-local state change is allowed under the write lock.
fn create_memory_transaction(
    ctx: &HandlerContext,
    input: &CreateMemoryInput,
    semantic_merge: Option<&SemanticMatch>,
    agent: Option<&str>,
) -> Result<CreateMemoryOutcome> {
    ctx.storage.with_transaction(|conn| {
        let outcome = match semantic_merge {
            Some(candidate) => {
                let current = reload_semantic_duplicate(
                    conn,
                    &candidate.memory,
                    &candidate.model,
                    &candidate.query_embedding,
                    candidate.threshold,
                )?;
                authorize_duplicate(conn, ctx, agent, &current)?;
                merge_existing_memory(conn, current, input)?
            }
            None => {
                create_memory_guarded(conn, input, |m| authorize_duplicate(conn, ctx, agent, m))?
            }
        };
        let (memory, event_type, params) = match &outcome {
            CreateMemoryOutcome::Created(memory) => {
                if input.defer_embedding {
                    enqueue_embedding_job(conn, memory.id)?;
                }
                (memory, "memory_created", json!({}))
            }
            CreateMemoryOutcome::Merged { memory, fields } => {
                (memory, "memory_updated", json!({"fields_changed": fields}))
            }
            CreateMemoryOutcome::Skipped(_) => return Ok(outcome),
        };

        let op_id = uuid::Uuid::new_v4().to_string();
        emit_best_effort(
            conn,
            &EnrichmentEvent {
                operation_id: &op_id,
                event_type,
                memory_id: Some(memory.id),
                version_id: None,
                triggered_by: "memory_create",
                agent_id: None,
                workspace: Some(memory.workspace.as_str()),
                params,
                outcome: json!({"id": memory.id}),
                status: "completed",
                dry_run: false,
            },
        );
        Ok(outcome)
    })
}

struct SemanticMatch {
    model: String,
    memory: Memory,
    similarity: f32,
    query_embedding: Vec<f32>,
    threshold: f32,
}

fn find_semantic_match(
    ctx: &HandlerContext,
    agent: Option<&str>,
    input: &CreateMemoryInput,
) -> Result<Option<SemanticMatch>> {
    let Some(threshold) = input
        .dedup_threshold
        .filter(|_| input.dedup_mode != DedupMode::Allow)
    else {
        return Ok(None);
    };
    let workspace = normalize_create_workspace(input.workspace.as_deref())?;
    let model = ctx.embedder.model_name().to_owned();
    let Ok(query_embedding) = ctx.embedder.embed(&input.content) else {
        // Preserve the exact-hash fallback if the provider is unavailable.
        return Ok(None);
    };

    if query_embedding.is_empty()
        || query_embedding.len() != ctx.embedder.dimensions()
        || !query_embedding.iter().all(|x| x.is_finite())
    {
        return Ok(None);
    }

    ctx.storage.with_connection(|conn| {
        // A deferred read snapshot makes row, embedding and tags consistent for
        // Skip/Reject without taking a write lock. Merge must still revalidate.
        let snapshot = conn.unchecked_transaction()?;
        let candidate = find_similar_by_embedding_for_model(
            &snapshot,
            &query_embedding,
            &input.scope,
            Some(&workspace),
            threshold,
            Some(&model),
        )?;
        if let Some((memory, _)) = &candidate {
            authorize_duplicate(&snapshot, ctx, agent, memory)?;
        }
        snapshot.commit()?;
        Ok(candidate.map(|(memory, similarity)| SemanticMatch {
            model,
            memory,
            similarity,
            query_embedding,
            threshold,
        }))
    })
}

pub fn memory_create(ctx: &HandlerContext, params: Value) -> Value {
    let agent = crate::mcp::permission::extract_agent_id(&params, ctx.principal.as_ref())
        .map(str::to_owned);
    let authorized_workspace = match crate::mcp::permission::authorize_defaulted_workspace(
        "memory_create",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => Some(ws),
        Err(denial) => {
            if ctx.principal.is_some() {
                return denial;
            }
            None
        }
    };
    let mut input: CreateMemoryInput = match serde_json::from_value(params) {
        Ok(i) => i,
        Err(e) => return ToolError::invalid_params(e.to_string()).into_value(),
    };
    if let Some(ws) = authorized_workspace {
        input.workspace = Some(ws);
    }
    if input.content.trim().is_empty() {
        return ToolError::invalid_params("Memory content cannot be empty or whitespace-only")
            .into_value();
    }

    let semantic = match find_semantic_match(ctx, agent.as_deref(), &input) {
        Ok(candidate) => candidate,
        Err(e @ EngramError::Unauthorized(_)) => return ToolError::from(e).into_value(),
        Err(e) => return json!({"error": e.to_string()}),
    };
    let semantic_merge = match (input.dedup_mode, semantic.as_ref()) {
        (DedupMode::Reject, Some(candidate)) => {
            let id = candidate.memory.id;
            let similarity = candidate.similarity;
            return ToolError::conflict(format!(
                "Similar memory detected (id={id}, similarity={similarity:.3}). Use dedup_mode='allow' to create anyway."
            ))
            .with_details(json!({"existing_id": id, "similarity": similarity}))
            .into_value();
        }
        (DedupMode::Skip, Some(candidate)) => return json!(candidate.memory),
        (DedupMode::Merge, candidate) => candidate,
        _ => None,
    };

    match create_memory_transaction(ctx, &input, semantic_merge, agent.as_deref()) {
        Ok(CreateMemoryOutcome::Created(memory)) => {
            // Committed: only now touch process-local derived state.
            ctx.fuzzy_engine.lock().add_to_vocabulary(&memory.content);
            if !input.defer_embedding {
                embed_after_commit(ctx, &memory);
            }
            ctx.search_cache
                .invalidate_for_workspace(Some(memory.workspace.as_str()));
            if let Some(ref manager) = ctx.realtime {
                manager.broadcast(RealtimeEvent::memory_created(
                    memory.id,
                    memory.content.clone(),
                    memory.workspace.clone(),
                ));
            }
            json!(memory)
        }
        Ok(CreateMemoryOutcome::Skipped(memory)) => {
            if input.defer_embedding && recover_dedup_embedding(ctx, &memory) {
                ctx.search_cache
                    .invalidate_for_workspace(Some(memory.workspace.as_str()));
            }
            json!(memory)
        }
        Ok(CreateMemoryOutcome::Merged { memory, fields }) => {
            if input.defer_embedding && semantic_merge.is_none() {
                recover_dedup_embedding(ctx, &memory);
            }
            // Tags/metadata can make this memory join a cached result set
            // where it was previously absent, so invalidate by workspace.
            ctx.search_cache
                .invalidate_for_workspace(Some(memory.workspace.as_str()));
            if let Some(ref manager) = ctx.realtime {
                manager.broadcast(RealtimeEvent::memory_updated(
                    memory.id,
                    fields,
                    memory.workspace.clone(),
                ));
            }
            json!(memory)
        }
        Err(e @ EngramError::Unauthorized(_)) => ToolError::from(e).into_value(),
        Err(EngramError::Conflict(message)) => ToolError::conflict(message).into_value(),
        Err(e) => json!({"error": e.to_string()}),
    }
}

pub fn context_seed(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::create_memory_batch;
    use std::collections::HashMap;

    #[derive(serde::Deserialize)]
    struct ContextSeedFact {
        content: String,
        category: Option<String>,
        confidence: Option<f32>,
    }

    #[derive(serde::Deserialize)]
    struct ContextSeedInput {
        entity_context: Option<String>,
        workspace: Option<String>,
        base_tags: Option<Vec<String>>,
        ttl_seconds: Option<i64>,
        disable_ttl: Option<bool>,
        facts: Vec<ContextSeedFact>,
    }

    let authorized_workspace = match crate::mcp::permission::authorize_defaulted_workspace(
        "context_seed",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => Some(ws),
        Err(denial) => {
            if ctx.principal.is_some() {
                return denial;
            }
            None
        }
    };

    let mut input: ContextSeedInput = match serde_json::from_value(params) {
        Ok(i) => i,
        Err(e) => return json!({"error": e.to_string()}),
    };
    if let Some(ws) = authorized_workspace {
        input.workspace = Some(ws);
    }

    if input.facts.is_empty() {
        return json!({"error": "facts must have at least 1 item"});
    }

    fn norm_tag(tag: &str) -> String {
        tag.trim()
            .trim_start_matches('#')
            .replace(' ', "_")
            .to_lowercase()
    }

    fn norm_entity(entity: &str) -> Option<String> {
        let e = entity.trim();
        if e.is_empty() || e.eq_ignore_ascii_case("general") {
            return None;
        }
        Some(format!("entity:{}", e.replace(' ', "_").to_lowercase()))
    }

    fn clamp_confidence(val: Option<f32>) -> f32 {
        val.unwrap_or(0.7).clamp(0.0, 1.0)
    }

    fn ttl_for_confidence(confidence: f32) -> Option<i64> {
        if confidence >= 0.85 {
            None
        } else if confidence >= 0.6 {
            Some(90 * 24 * 60 * 60)
        } else {
            Some(30 * 24 * 60 * 60)
        }
    }

    let mut entity_context = input
        .entity_context
        .unwrap_or_else(|| "General".to_string());
    if entity_context.len() > 200 {
        entity_context.truncate(200);
    }
    let entity_tag = norm_entity(&entity_context);
    let base_tags: Vec<String> = input
        .base_tags
        .unwrap_or_default()
        .iter()
        .map(|t| norm_tag(t))
        .filter(|t| !t.is_empty())
        .collect();
    let ttl_override = input.ttl_seconds;
    let disable_ttl = input.disable_ttl.unwrap_or(false);

    let mut inputs = Vec::with_capacity(input.facts.len());

    for fact in input.facts {
        let content = fact.content.trim().to_string();
        if content.is_empty() {
            continue;
        }

        let category = fact.category.unwrap_or_else(|| "fact".to_string());
        let confidence = clamp_confidence(fact.confidence);
        let ttl_seconds = if disable_ttl {
            None
        } else if let Some(ttl) = ttl_override {
            if ttl <= 0 {
                None
            } else {
                Some(ttl)
            }
        } else {
            ttl_for_confidence(confidence)
        };
        let (tier, ttl) = if let Some(ttl) = ttl_seconds {
            (MemoryTier::Daily, Some(ttl))
        } else {
            (MemoryTier::Permanent, None)
        };

        let rich_content = if entity_context.eq_ignore_ascii_case("General") {
            content.clone()
        } else {
            format!("[{}] {}", entity_context.trim(), content)
        };

        let mut tags = base_tags.clone();
        tags.push("origin:seed".to_string());
        tags.push("status:unverified".to_string());
        tags.push(format!("category:{}", norm_tag(&category)));
        tags.push(format!("confidence:{:.2}", confidence));
        if let Some(et) = &entity_tag {
            tags.push(et.clone());
        }
        tags.sort();
        tags.dedup();

        let mut metadata: HashMap<String, Value> = HashMap::new();
        metadata.insert("origin".to_string(), json!("seed"));
        metadata.insert("status".to_string(), json!("unverified"));
        metadata.insert("confidence".to_string(), json!(confidence));
        metadata.insert("entity_context".to_string(), json!(entity_context));
        metadata.insert("category".to_string(), json!(category));
        metadata.insert(
            "seeded_at".to_string(),
            json!(chrono::Utc::now().to_rfc3339()),
        );

        inputs.push(CreateMemoryInput {
            content: rich_content,
            memory_type: MemoryType::Context,
            tags,
            metadata,
            importance: None,
            scope: MemoryScope::Global,
            workspace: input.workspace.clone(),
            tier,
            defer_embedding: false,
            ttl_seconds: ttl,
            dedup_mode: DedupMode::Allow,
            dedup_threshold: None,
            event_time: None,
            event_duration_seconds: None,
            trigger_pattern: None,
            summary_of_id: None,
            media_url: None,
        });
    }

    if inputs.is_empty() {
        return ToolError::invalid_params("facts must contain at least one non-empty content")
            .into_value();
    }

    let total_facts = inputs.len() as u64;
    ctx.reporter().step(
        0,
        total_facts,
        format!("Starting context seed of {total_facts} facts"),
    );

    let result = ctx
        .storage
        .with_transaction(|conn| create_memory_batch(conn, &inputs));

    match result {
        Ok(batch) => {
            ctx.reporter().complete(
                total_facts,
                format!(
                    "Context seed completed: {} created, {} failed",
                    batch.total_created, batch.total_failed
                ),
            );

            for memory in &batch.created {
                embed_after_commit(ctx, memory);
            }

            ctx.search_cache
                .invalidate_for_workspace(input.workspace.as_deref());

            {
                let mut fuzzy = ctx.fuzzy_engine.lock();
                for memory in &batch.created {
                    fuzzy.add_to_vocabulary(&memory.content);
                }
            }

            for memory in &batch.created {
                if let Some(ref manager) = ctx.realtime {
                    manager.broadcast(RealtimeEvent::memory_created(
                        memory.id,
                        memory.content.clone(),
                        memory.workspace.clone(),
                    ));
                }
            }

            json!({
                "status": "success",
                "seeded_count": batch.total_created,
                "memory_ids": batch.created.iter().map(|m| m.id).collect::<Vec<_>>(),
                "entity": if entity_context.is_empty() { "General" } else { entity_context.as_str() },
                "failed": batch.failed
            })
        }
        Err(e) => ToolError::from(e).into_value(),
    }
}

pub fn memory_create_daily(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::queries::create_memory;

    let content = match params.get("content").and_then(|v| v.as_str()) {
        Some(c) => c.to_string(),
        None => return ToolError::missing_argument("content").into_value(),
    };

    let memory_type = params
        .get("type")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(MemoryType::Note);

    let tags: Vec<String> = params
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    let metadata: std::collections::HashMap<String, serde_json::Value> = params
        .get("metadata")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    let importance = params
        .get("importance")
        .and_then(|v| v.as_f64())
        .map(|v| v as f32);

    let ttl_seconds = params
        .get("ttl_seconds")
        .and_then(|v| v.as_i64())
        .unwrap_or(86400);

    let workspace = match crate::mcp::permission::authorize_defaulted_workspace(
        "memory_create_daily",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => Some(ws),
        Err(denial) => return denial,
    };

    let input = CreateMemoryInput {
        content,
        memory_type,
        tags,
        metadata,
        importance,
        scope: Default::default(),
        workspace,
        tier: MemoryTier::Daily,
        defer_embedding: false,
        ttl_seconds: Some(ttl_seconds),
        dedup_mode: Default::default(),
        dedup_threshold: None,
        event_time: None,
        event_duration_seconds: None,
        trigger_pattern: None,
        summary_of_id: None,
        media_url: None,
    };

    ctx.storage
        .with_transaction(|conn| {
            let memory = create_memory(conn, &input)?;
            Ok(json!(memory))
        })
        .unwrap_or_else(|e| ToolError::from(e).into_value())
}

pub fn memory_create_episodic(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::create_memory;
    use chrono::DateTime;

    let content = match params.get("content").and_then(|v| v.as_str()) {
        Some(c) => c.to_string(),
        None => return ToolError::missing_argument("content").into_value(),
    };

    let event_time = match params.get("event_time").and_then(|v| v.as_str()) {
        Some(s) => match DateTime::parse_from_rfc3339(s) {
            Ok(dt) => Some(dt.with_timezone(&chrono::Utc)),
            Err(e) => {
                return ToolError::invalid_params(format!("Invalid event_time format: {}", e))
                    .into_value()
            }
        },
        None => return ToolError::missing_argument("event_time").into_value(),
    };

    let event_duration_seconds = params
        .get("event_duration_seconds")
        .and_then(|v| v.as_i64());
    let tags: Vec<String> = params
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let metadata: std::collections::HashMap<String, Value> = params
        .get("metadata")
        .and_then(|v| v.as_object())
        .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let importance = params
        .get("importance")
        .and_then(|v| v.as_f64())
        .map(|f| f as f32);
    let workspace = match crate::mcp::permission::authorize_defaulted_workspace(
        "memory_create_episodic",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => Some(ws),
        Err(denial) => return denial,
    };

    let input = CreateMemoryInput {
        content,
        memory_type: MemoryType::Episodic,
        tags,
        metadata,
        importance,
        scope: MemoryScope::Global,
        workspace,
        tier: MemoryTier::Permanent,
        defer_embedding: false,
        ttl_seconds: None,
        dedup_mode: DedupMode::Allow,
        dedup_threshold: None,
        event_time,
        event_duration_seconds,
        trigger_pattern: None,
        summary_of_id: None,
        media_url: None,
    };

    ctx.storage
        .with_transaction(|conn| {
            let memory = create_memory(conn, &input)?;
            Ok(json!(memory))
        })
        .unwrap_or_else(|e| ToolError::from(e).into_value())
}

pub fn memory_create_procedural(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::create_memory;

    let content = match params.get("content").and_then(|v| v.as_str()) {
        Some(c) => c.to_string(),
        None => return ToolError::missing_argument("content").into_value(),
    };

    let trigger_pattern = match params.get("trigger_pattern").and_then(|v| v.as_str()) {
        Some(p) => Some(p.to_string()),
        None => return ToolError::missing_argument("trigger_pattern").into_value(),
    };

    let tags: Vec<String> = params
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let metadata: std::collections::HashMap<String, Value> = params
        .get("metadata")
        .and_then(|v| v.as_object())
        .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let importance = params
        .get("importance")
        .and_then(|v| v.as_f64())
        .map(|f| f as f32);
    let workspace = match crate::mcp::permission::authorize_defaulted_workspace(
        "memory_create_procedural",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => Some(ws),
        Err(denial) => return denial,
    };

    let input = CreateMemoryInput {
        content,
        memory_type: MemoryType::Procedural,
        tags,
        metadata,
        importance,
        scope: MemoryScope::Global,
        workspace,
        tier: MemoryTier::Permanent,
        defer_embedding: false,
        ttl_seconds: None,
        dedup_mode: DedupMode::Allow,
        dedup_threshold: None,
        event_time: None,
        event_duration_seconds: None,
        trigger_pattern,
        summary_of_id: None,
        media_url: None,
    };

    ctx.storage
        .with_transaction(|conn| {
            let memory = create_memory(conn, &input)?;
            Ok(json!(memory))
        })
        .unwrap_or_else(|e| ToolError::from(e).into_value())
}

pub fn memory_create_section(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::create_section_memory;

    let title = match params.get("title").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return ToolError::missing_argument("title").into_value(),
    };

    let content = params.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let parent_id = params.get("parent_id").and_then(|v| v.as_i64());
    let level = params.get("level").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
    let workspace = match crate::mcp::permission::authorize_defaulted_workspace(
        "memory_create_section",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => ws,
        Err(denial) => return denial,
    };

    ctx.storage
        .with_connection(|conn| {
            let memory =
                create_section_memory(conn, title, content, parent_id, level, Some(&workspace))?;
            Ok(json!(memory))
        })
        .unwrap_or_else(|e| ToolError::from(e).into_value())
}

pub fn memory_create_batch(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::queries::{BatchCreateResult, BatchError};

    let memories = match params.get("memories").and_then(|v| v.as_array()) {
        Some(arr) => arr,
        None => return ToolError::missing_argument("memories").into_value(),
    };

    if memories.is_empty() {
        return ToolError::invalid_params("memories array cannot be empty").into_value();
    }

    // Items without a workspace land in the default workspace; every item must
    // be inside the principal's workspaces before anything is written.
    if let Some(denial) = crate::mcp::workspace_guard::denial_for_batch_item_workspaces(
        ctx.principal.as_ref(),
        "memory_create_batch",
        memories,
        crate::mcp::workspace_guard::DEFAULT_WORKSPACE,
    ) {
        return denial;
    }

    let total = memories.len() as u64;
    ctx.reporter().step(
        0,
        total,
        format!("Starting batch creation of {total} memories"),
    );

    let result = ctx.storage.with_transaction(|conn| {
        let mut created = Vec::new();
        let mut failed = Vec::new();
        // The same memory ID may appear twice in the batch with different
        // outcomes. Only entries that inserted own immediate embedding.
        let mut immediate_indices = Vec::new();
        let mut changed_workspaces = std::collections::HashSet::new();

        for (index, m) in memories.iter().enumerate() {
            let step_num = (index + 1) as u64;
            let input: CreateMemoryInput = match serde_json::from_value(m.clone()) {
                Ok(inp) => inp,
                Err(e) => {
                    ctx.reporter().step(
                        step_num,
                        total,
                        format!("Failed deserializing batch item {step_num}/{total}: {e}"),
                    );
                    failed.push(BatchError {
                        index,
                        id: None,
                        error: format!("Invalid memory input: {e}"),
                    });
                    continue;
                }
            };

            let agent = crate::mcp::permission::extract_agent_id(&params, ctx.principal.as_ref())
                .or_else(|| crate::mcp::permission::extract_agent_id(m, ctx.principal.as_ref()));
            match create_memory_guarded(conn, &input, |target| {
                authorize_duplicate(conn, ctx, agent, target)
            }) {
                Ok(outcome) => {
                    match &outcome {
                        CreateMemoryOutcome::Created(memory) => {
                            if input.defer_embedding {
                                // Atomic with the item's insert: an enqueue failure
                                // aborts the batch transaction rather than orphaning it.
                                enqueue_embedding_job(conn, memory.id)?;
                            } else {
                                immediate_indices.push(created.len());
                            }
                            changed_workspaces.insert(memory.workspace.clone());
                        }
                        CreateMemoryOutcome::Merged { memory, .. } => {
                            changed_workspaces.insert(memory.workspace.clone());
                        }
                        CreateMemoryOutcome::Skipped(_) => {}
                    }
                    ctx.reporter().step(
                        step_num,
                        total,
                        format!("Created batch memory {step_num}/{total}"),
                    );
                    created.push(outcome.into_memory());
                }
                Err(e) => {
                    ctx.reporter().step(
                        step_num,
                        total,
                        format!("Failed creating batch item {step_num}/{total}: {e}"),
                    );
                    failed.push(BatchError {
                        index,
                        id: None,
                        error: e.to_string(),
                    });
                }
            }
        }

        Ok((
            BatchCreateResult {
                total_created: created.len(),
                total_failed: failed.len(),
                created,
                failed,
            },
            immediate_indices,
            changed_workspaces,
        ))
    });

    match result {
        Ok((batch, immediate_indices, changed_workspaces)) => {
            for index in immediate_indices {
                embed_after_commit(ctx, &batch.created[index]);
            }
            for workspace in changed_workspaces {
                ctx.search_cache.invalidate_for_workspace(Some(&workspace));
            }

            ctx.reporter().complete(
                total,
                format!(
                    "Batch creation completed: {} created, {} failed",
                    batch.total_created, batch.total_failed
                ),
            );
            json!(batch)
        }
        Err(e) => ToolError::from(e).into_value(),
    }
}
