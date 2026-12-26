//! Shared second phase for BM25 and vector ranking.
use std::collections::HashMap;

use rusqlite::{params_from_iter, Connection};

use crate::error::Result;
use crate::storage::queries::memory_from_row;
use crate::types::{Memory, MemoryId};

/// Memories hydrated per SQL statement (well below SQLite's variable limit).
pub(super) const HYDRATION_CHUNK: usize = 500;

/// Preserve the 20 columns previously selected by both search paths, including
/// workspace and tier (#10). As before, `memory_from_row` supplies defaults for
/// omitted hash, event, procedure, media and stability fields.
const MEMORY_COLUMNS: &str = "m.id, m.content, m.memory_type, m.importance, m.access_count,
                m.created_at, m.updated_at, m.last_accessed_at, m.owner_id,
                m.visibility, m.version, m.has_embedding, m.metadata,
                m.scope_type, m.scope_id, m.expires_at,
                m.workspace, m.tier, m.lifecycle_state, m.summary_of_id";

/// Load memories and their tags with two statements per [`HYDRATION_CHUNK`] IDs.
pub(super) fn load_memories_with_tags(
    conn: &Connection,
    ids: &[MemoryId],
) -> Result<HashMap<MemoryId, Memory>> {
    let mut memories = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(HYDRATION_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");

        let mut stmt = conn.prepare(&format!(
            "SELECT {MEMORY_COLUMNS} FROM memories m WHERE m.id IN ({placeholders})"
        ))?;
        let mut rows = stmt.query(params_from_iter(chunk))?;
        while let Some(row) = rows.next()? {
            let memory = memory_from_row(row)?;
            memories.insert(memory.id, memory);
        }

        // `load_tags` has no ORDER BY: it walks the (memory_id, tag_id) primary
        // key, so its tags come out by tag ID. State that order explicitly here.
        let mut tag_stmt = conn.prepare(&format!(
            "SELECT mt.memory_id, t.name FROM memory_tags mt
             JOIN tags t ON t.id = mt.tag_id
             WHERE mt.memory_id IN ({placeholders})
             ORDER BY mt.memory_id, mt.tag_id"
        ))?;
        let mut tag_rows = tag_stmt.query(params_from_iter(chunk))?;
        while let Some(row) = tag_rows.next()? {
            let memory_id: MemoryId = row.get(0)?;
            let tag: String = row.get(1)?;
            if let Some(memory) = memories.get_mut(&memory_id) {
                memory.tags.push(tag);
            }
        }
    }
    Ok(memories)
}
