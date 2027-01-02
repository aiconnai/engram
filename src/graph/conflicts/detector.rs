use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::error::{EngramError, Result};
use rusqlite::Connection;

use super::{Conflict, ConflictType, Severity};
use crate::graph::conflicts::helpers::{dfs_detect_cycle, load_all_edges, table_exists};
use crate::graph::conflicts::types::CONTRADICTING_PAIRS;

// =============================================================================
// ConflictDetector
// =============================================================================

/// Detects conflicts in the `crossrefs` graph.
pub struct ConflictDetector;

impl ConflictDetector {
    /// Run all detectors and return a combined, deduplicated list of conflicts.
    pub fn detect_all(conn: &Connection) -> Result<Vec<Conflict>> {
        let mut conflicts = Vec::new();
        conflicts.extend(Self::detect_contradictions(conn)?);
        conflicts.extend(Self::detect_temporal_inconsistencies(conn)?);
        conflicts.extend(Self::detect_cycles(conn)?);
        conflicts.extend(Self::detect_orphans(conn)?);
        Ok(conflicts)
    }

    /// Find edges where A→B has contradicting edge types
    /// (e.g. both "supports" and "contradicts" for the same pair).
    pub fn detect_contradictions(conn: &Connection) -> Result<Vec<Conflict>> {
        // Load all active edges from crossrefs.
        let edges = load_all_edges(conn)?;

        // Group deterministically by (from_id, to_id).
        let mut by_pair: BTreeMap<(i64, i64), Vec<super::helpers::EdgeRow>> = BTreeMap::new();
        for edge in edges {
            by_pair
                .entry((edge.from_id, edge.to_id))
                .or_default()
                .push(edge);
        }

        let mut conflicts = Vec::new();

        for ((from_id, to_id), group) in &by_pair {
            let relations: Vec<&str> = group.iter().map(|e| e.relation_type.as_str()).collect();

            for &(a, b) in CONTRADICTING_PAIRS {
                if relations.contains(&a) && relations.contains(&b) {
                    // Only include the contradicting edges themselves, never unrelated edges on (from_id, to_id).
                    let involved_ids: Vec<i64> = group
                        .iter()
                        .filter(|e| e.relation_type == a || e.relation_type == b)
                        .map(|e| e.id)
                        .collect();
                    conflicts.push(Conflict {
                        id: 0,
                        conflict_type: ConflictType::DirectContradiction,
                        edge_ids: involved_ids,
                        description: format!(
                            "Contradicting relations '{}' and '{}' between nodes {} and {}",
                            a, b, from_id, to_id
                        ),
                        severity: Severity::High,
                        resolved_at: None,
                        resolution_strategy: None,
                    });
                }
            }
        }

        Ok(conflicts)
    }

    /// Find `crossrefs` rows with invalid/inverted temporal validity windows
    /// (`valid_to IS NOT NULL AND julianday(valid_to) < julianday(valid_from)`).
    pub fn detect_temporal_inconsistencies(conn: &Connection) -> Result<Vec<Conflict>> {
        if !table_exists(conn, "crossrefs")? {
            return Ok(Vec::new());
        }

        let sql = "
            SELECT id, from_id, to_id, edge_type, valid_from, valid_to
            FROM   crossrefs
            WHERE  valid_to IS NOT NULL
              AND  julianday(valid_to) < julianday(valid_from)
            ORDER  BY id ASC
        ";

        let mut stmt = conn.prepare(sql).map_err(EngramError::Database)?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(EngramError::Database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(EngramError::Database)?;

        let conflicts = rows
            .into_iter()
            .map(|(edge_id, from_id, to_id, rel, valid_from, valid_to)| Conflict {
                id: 0,
                conflict_type: ConflictType::TemporalInconsistency,
                edge_ids: vec![edge_id],
                description: format!(
                    "Temporal inconsistency on '{}' edge {} between nodes {} and {}: valid_to ({}) precedes valid_from ({})",
                    rel, edge_id, from_id, to_id, valid_to, valid_from
                ),
                severity: Severity::Medium,
                resolved_at: None,
                resolution_strategy: None,
            })
            .collect();

        Ok(conflicts)
    }

    /// Detect cycles in the directed active `crossrefs` graph using iterative DFS.
    ///
    /// Returns one conflict per cycle found, listing the edge IDs that form
    /// that cycle in deterministic node order.
    pub fn detect_cycles(conn: &Connection) -> Result<Vec<Conflict>> {
        if !table_exists(conn, "crossrefs")? {
            return Ok(Vec::new());
        }

        let edges = load_all_edges(conn)?;

        // Build adjacency list: from_id -> Vec<(to_id, edge_id)>
        let mut adj: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
        for edge in &edges {
            adj.entry(edge.from_id)
                .or_default()
                .push((edge.to_id, edge.id));
        }

        let all_nodes: BTreeSet<i64> = edges.iter().flat_map(|e| [e.from_id, e.to_id]).collect();

        let mut visited: HashSet<i64> = HashSet::new();
        let mut rec_stack: HashSet<i64> = HashSet::new();
        let mut conflicts = Vec::new();

        for &start in &all_nodes {
            if !visited.contains(&start) {
                dfs_detect_cycle(start, &adj, &mut visited, &mut rec_stack, &mut conflicts);
            }
        }

        Ok(conflicts)
    }

    /// Find active `crossrefs` rows whose `from_id` or `to_id` do not exist as
    /// active (`valid_to IS NULL`) rows in `memories`.
    pub fn detect_orphans(conn: &Connection) -> Result<Vec<Conflict>> {
        let cr_exists = table_exists(conn, "crossrefs")?;
        let mem_exists = table_exists(conn, "memories")?;

        if !cr_exists || !mem_exists {
            return Ok(Vec::new());
        }

        let sql = "
            SELECT cr.id, cr.from_id, cr.to_id
            FROM   crossrefs cr
            WHERE  cr.valid_to IS NULL
              AND (NOT EXISTS (SELECT 1 FROM memories m WHERE m.id = cr.from_id AND m.valid_to IS NULL)
                OR NOT EXISTS (SELECT 1 FROM memories m WHERE m.id = cr.to_id AND m.valid_to IS NULL))
            ORDER  BY cr.id ASC
        ";

        let mut stmt = conn.prepare(sql).map_err(EngramError::Database)?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(EngramError::Database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(EngramError::Database)?;

        let conflicts = rows
            .into_iter()
            .map(|(edge_id, from_id, to_id)| Conflict {
                id: 0,
                conflict_type: ConflictType::OrphanedReference,
                edge_ids: vec![edge_id],
                description: format!(
                    "Edge {} references missing or soft-deleted memory node(s): from_id={}, to_id={}",
                    edge_id, from_id, to_id
                ),
                severity: Severity::Critical,
                resolved_at: None,
                resolution_strategy: None,
            })
            .collect();

        Ok(conflicts)
    }
}
