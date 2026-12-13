use super::*;
use crate::embedding::{cosine_similarity, get_embedding};
use rusqlite::OptionalExtension;

/// Find a memory by content hash within the same scope and workspace (exact duplicate detection)
///
/// Deduplication respects both scope and workspace isolation:
/// - User-scoped memories only dedupe against other memories with same user_id
/// - Session-scoped memories only dedupe against other memories with same session_id
/// - Global memories only dedupe against other global memories
/// - All deduplication is workspace-scoped (memories in different workspaces are never duplicates)
pub fn find_by_content_hash(
    conn: &Connection,
    content_hash: &str,
    scope: &MemoryScope,
    workspace: Option<&str>,
) -> Result<Option<Memory>> {
    let now = Utc::now().to_rfc3339();
    let scope_type = scope.scope_type();
    let scope_id = scope.scope_id().map(|s| s.to_string());
    let workspace = workspace.unwrap_or("default");

    let mut stmt = conn.prepare_cached(
        "SELECT id, content, memory_type, importance, access_count,
                created_at, updated_at, last_accessed_at, owner_id,
                visibility, version, has_embedding, metadata,
                scope_type, scope_id, workspace, tier, expires_at, content_hash,
                event_time, event_duration_seconds, trigger_pattern, procedure_success_count,
                procedure_failure_count, summary_of_id, lifecycle_state, media_url, stability
         FROM memories
         WHERE content_hash = ? AND valid_to IS NULL
           AND (expires_at IS NULL OR expires_at > ?)
           AND scope_type = ?
           AND (scope_id = ? OR (scope_id IS NULL AND ? IS NULL))
           AND workspace = ?
         LIMIT 1",
    )?;

    let result = stmt
        .query_row(
            params![content_hash, now, scope_type, scope_id, scope_id, workspace],
            memory_from_row,
        )
        .optional()?;

    if let Some(mut memory) = result {
        memory.tags = load_tags(conn, memory.id)?;
        Ok(Some(memory))
    } else {
        Ok(None)
    }
}

/// Find the most similar memory to given embedding within the same scope AND workspace (semantic duplicate detection)
///
/// Returns the memory with the highest similarity score if it meets the threshold.
/// Only checks memories that have embeddings computed.
pub fn find_similar_by_embedding(
    conn: &Connection,
    query_embedding: &[f32],
    scope: &MemoryScope,
    workspace: Option<&str>,
    threshold: f32,
) -> Result<Option<(Memory, f32)>> {
    find_similar_by_embedding_for_model(conn, query_embedding, scope, workspace, threshold, None)
}

/// Provider-backed callers supply their model. Only the legacy vector-only API
/// lacks an identity. Selection and revalidation must use the same predicate.
pub(crate) fn find_similar_by_embedding_for_model(
    conn: &Connection,
    query_embedding: &[f32],
    scope: &MemoryScope,
    workspace: Option<&str>,
    threshold: f32,
    model: Option<&str>,
) -> Result<Option<(Memory, f32)>> {
    let now = Utc::now().to_rfc3339();
    let scope_type = scope.scope_type();
    let scope_id = scope.scope_id().map(|s| s.to_string());
    let workspace = workspace.unwrap_or("default");

    // Get all memories with embeddings in the same scope AND workspace
    let mut stmt = conn.prepare_cached(
        "SELECT id, content, memory_type, importance, access_count,
                created_at, updated_at, last_accessed_at, owner_id,
                visibility, version, has_embedding, metadata,
                scope_type, scope_id, workspace, tier, expires_at, content_hash,
                event_time, event_duration_seconds, trigger_pattern, procedure_success_count,
                procedure_failure_count, summary_of_id, lifecycle_state, media_url, stability
         FROM memories
         WHERE has_embedding = 1 AND valid_to IS NULL
           AND (expires_at IS NULL OR expires_at > ?)
           AND scope_type = ?
           AND (scope_id = ? OR (scope_id IS NULL AND ? IS NULL))
           AND workspace = ?",
    )?;

    let memories: Vec<Memory> = stmt
        .query_map(
            params![now, scope_type, scope_id, scope_id, workspace],
            memory_from_row,
        )?
        .collect::<std::result::Result<_, _>>()?;

    let mut best_match: Option<(Memory, f32)> = None;

    for memory in memories {
        if let Some(embedding) = matching_vector(conn, memory.id, model, query_embedding.len())? {
            let similarity = cosine_similarity(query_embedding, &embedding);
            if similarity.is_finite() && similarity >= threshold {
                match &best_match {
                    None => best_match = Some((memory, similarity)),
                    Some((_, best_score)) if similarity > *best_score => {
                        best_match = Some((memory, similarity));
                    }
                    _ => {}
                }
            }
        }
    }

    // Load tags for the best match
    if let Some((mut memory, score)) = best_match {
        memory.tags = load_tags(conn, memory.id)?;
        Ok(Some((memory, score)))
    } else {
        Ok(None)
    }
}

fn matching_vector(
    conn: &Connection,
    id: MemoryId,
    model: Option<&str>,
    dimensions: usize,
) -> Result<Option<Vec<f32>>> {
    let Some(model) = model else {
        return get_embedding(conn, id);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT embedding FROM embeddings
         WHERE memory_id=? AND model=? AND dimensions=? AND length(embedding)=4*dimensions",
    )?;
    let bytes: Option<Vec<u8>> = stmt
        .query_row(params![id, model, dimensions], |row| row.get(0))
        .optional()?;
    Ok(bytes
        .and_then(|bytes| crate::search::decode_embedding_blob(&bytes, dimensions))
        .filter(|vector| !vector.is_empty() && vector.iter().all(|x| x.is_finite())))
}

/// Revalidate the selected semantic target under the caller's write lock.
/// A concurrent metadata-only update may advance its version: if the original
/// content and dedup criteria still match, merge from the current row and tags.
pub(crate) fn reload_semantic_duplicate(
    conn: &Connection,
    candidate: &Memory,
    model: &str,
    query_embedding: &[f32],
    threshold: f32,
) -> Result<Memory> {
    let now = Utc::now().to_rfc3339();
    let mut stmt = conn.prepare_cached(
        "SELECT id, content, memory_type, importance, access_count,
                created_at, updated_at, last_accessed_at, owner_id,
                visibility, version, has_embedding, metadata,
                scope_type, scope_id, workspace, tier, expires_at, content_hash,
                event_time, event_duration_seconds, trigger_pattern, procedure_success_count,
                procedure_failure_count, summary_of_id, lifecycle_state, media_url, stability
         FROM memories
         WHERE id = ? AND valid_to IS NULL AND (expires_at IS NULL OR expires_at > ?)
           AND scope_type = ? AND scope_id IS ? AND workspace = ?
           AND content = ? AND content_hash IS ? AND version >= ? AND has_embedding = 1",
    )?;
    let mut memory = stmt
        .query_row(
            params![
                candidate.id,
                now,
                candidate.scope.scope_type(),
                candidate.scope.scope_id(),
                candidate.workspace,
                candidate.content,
                candidate.content_hash,
                candidate.version,
            ],
            memory_from_row,
        )
        .optional()?
        .ok_or_else(stale_semantic_target)?;

    // A rebuilt embedding may change the score without changing the version.
    // Only compare the one vector here; the provider and scan stay outside the lock.
    if !matching_vector(conn, memory.id, Some(model), query_embedding.len())?.is_some_and(
        |embedding| {
            let score = cosine_similarity(query_embedding, &embedding);
            score.is_finite() && score >= threshold
        },
    ) {
        return Err(stale_semantic_target());
    }
    memory.tags = load_tags(conn, memory.id)?;
    Ok(memory)
}

fn stale_semantic_target() -> EngramError {
    EngramError::Conflict("Similar memory changed before merge; retry to re-evaluate.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    #[test]
    fn exact_lookup_does_not_treat_a_row_decode_error_as_no_match() {
        let storage = Storage::open_in_memory().unwrap();
        let input = CreateMemoryInput {
            content: "exact dedup read failure".to_string(),
            defer_embedding: true,
            ..Default::default()
        };
        storage
            .with_connection(|conn| {
                let first = create_memory(conn, &input)?;
                let hash = compute_content_hash(&input.content);
                assert!(find_by_content_hash(conn, "absent hash", &input.scope, None)?.is_none());

                // Ordinary SQLite TEXT affinity accepts this BLOB, but decoding
                // the matching row as a Memory must fail rather than hide it.
                conn.execute(
                    "UPDATE memories SET content = x'ff' WHERE id = ?",
                    [first.id],
                )?;
                assert!(matches!(
                    find_by_content_hash(conn, &hash, &input.scope, None),
                    Err(EngramError::Database(rusqlite::Error::InvalidColumnType(
                        ..
                    )))
                ));
                assert!(create_memory(
                    conn,
                    &CreateMemoryInput {
                        dedup_mode: DedupMode::Skip,
                        ..input.clone()
                    }
                )
                .is_err());
                let count: i64 =
                    conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
                assert_eq!(count, 1);
                Ok(())
            })
            .unwrap();
    }
}
