use super::*;

/// Delete a memory (soft delete by setting valid_to)
pub fn delete_memory(conn: &Connection, id: i64) -> Result<()> {
    with_memory_savepoint(conn, || delete_memory_inner(conn, id))
}

fn delete_memory_inner(conn: &Connection, id: i64) -> Result<()> {
    let now = Utc::now().to_rfc3339();

    // Get memory info before deletion for event data
    let memory_info: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT workspace, memory_type FROM memories WHERE id = ? AND valid_to IS NULL",
        )
        .and_then(|mut stmt| stmt.query_row(params![id], |row| Ok((row.get(0)?, row.get(1)?))))
        .ok();

    let affected = conn
        .prepare_cached("UPDATE memories SET valid_to = ? WHERE id = ? AND valid_to IS NULL")?
        .execute(params![now, id])?;

    if affected == 0 {
        return Err(EngramError::NotFound(id));
    }

    // Also invalidate cross-references
    conn.prepare_cached(
        "UPDATE crossrefs SET valid_to = ? WHERE (from_id = ? OR to_id = ?) AND valid_to IS NULL",
    )?
    .execute(params![now, id, id])?;

    // Record event for sync delta tracking
    let (workspace, memory_type) =
        memory_info.unwrap_or(("default".to_string(), "unknown".to_string()));
    record_event(
        conn,
        MemoryEventType::Deleted,
        Some(id),
        None,
        serde_json::json!({
            "workspace": workspace,
            "memory_type": memory_type,
        }),
    )?;

    // Update sync state (version now tracks event count for delta sync)
    crate::storage::queries::advance_sync_head(conn, 1)?;

    Ok(())
}

/// Soft-delete a live memory through [`delete_memory`], returning `Ok(false)` when
/// the target is already soft-deleted or missing instead of [`EngramError::NotFound`].
pub(crate) fn delete_memory_if_active(conn: &Connection, id: i64) -> Result<bool> {
    match delete_memory(conn, id) {
        Ok(()) => Ok(true),
        Err(EngramError::NotFound(_)) => Ok(false),
        Err(err) => Err(err),
    }
}
