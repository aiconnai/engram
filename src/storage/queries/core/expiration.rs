use super::*;

/// Set expiration on an existing memory
///
/// # Arguments
/// * `conn` - Database connection
/// * `id` - Memory ID
/// * `ttl_seconds` - Time-to-live in seconds (0 = remove expiration, None = no change)
pub fn set_memory_expiration(
    conn: &Connection,
    id: i64,
    ttl_seconds: Option<i64>,
) -> Result<Memory> {
    // Verify memory exists and is not expired
    let _ = get_memory_internal(conn, id, false)?;

    match ttl_seconds {
        Some(0) => {
            // Remove expiration
            conn.execute(
                "UPDATE memories SET expires_at = NULL, updated_at = ? WHERE id = ?",
                params![Utc::now().to_rfc3339(), id],
            )?;
        }
        Some(ttl) => {
            // Set new expiration
            let expires_at = expiry_after(Utc::now(), ttl)?.to_rfc3339();
            conn.execute(
                "UPDATE memories SET expires_at = ?, updated_at = ? WHERE id = ?",
                params![expires_at, Utc::now().to_rfc3339(), id],
            )?;
        }
        None => {
            // No change - don't record event or update sync state
            return get_memory_internal(conn, id, false);
        }
    }

    // Record event for sync delta tracking
    record_event(
        conn,
        MemoryEventType::Updated,
        Some(id),
        None,
        serde_json::json!({
            "changed_fields": ["expires_at"],
            "action": "set_expiration",
        }),
    )?;

    // Update sync state (version now tracks event count for delta sync)
    conn.execute(
        "UPDATE sync_state SET pending_changes = pending_changes + 1, version = (SELECT MAX(id) FROM memory_events) WHERE id = 1",
        [],
    )?;

    get_memory_internal(conn, id, false)
}

/// Soft-delete expired memories and publish one delta tombstone per ID.
/// Keep the selection and all effects in the caller's transaction, or create
/// one when invoked directly on a connection.
pub fn cleanup_expired_memories(conn: &Connection) -> Result<i64> {
    if !conn.is_autocommit() {
        return cleanup_expired_in_transaction(conn);
    }
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let deleted = cleanup_expired_in_transaction(&tx)?;
    tx.commit()?;
    Ok(deleted)
}

fn cleanup_expired_in_transaction(conn: &Connection) -> Result<i64> {
    let ids = {
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM memories
             WHERE expires_at IS NOT NULL AND expires_at <= ? AND valid_to IS NULL ORDER BY id",
        )?;
        let rows = stmt.query_map([Utc::now().to_rfc3339()], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<Vec<i64>>>()?
    };
    if ids.is_empty() {
        return Ok(0);
    }

    let mut tags = conn.prepare_cached("DELETE FROM memory_tags WHERE memory_id = ?")?;
    let mut entities = conn.prepare_cached("DELETE FROM memory_entities WHERE memory_id = ?")?;
    for &id in &ids {
        delete_memory(conn, id)?;
        tags.execute([id])?;
        entities.execute([id])?;
    }
    Ok(ids.len() as i64)
}

/// Get count of expired memories (for monitoring)
pub fn count_expired_memories(conn: &Connection) -> Result<i64> {
    let now = Utc::now().to_rfc3339();

    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memories
         WHERE expires_at IS NOT NULL AND expires_at <= ? AND valid_to IS NULL",
        params![now],
        |row| row.get(0),
    )?;

    Ok(count)
}
