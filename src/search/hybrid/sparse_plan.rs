//! The vector scan and the eligibility probes must stay linear when
//! `embeddings` grew after `ANALYZE`.
//!
//! The statistics then still promise a single vector. A planner that trusts
//! them may read the whole table again for every memory. These tests run the
//! production queries and count their work, not their time or plan text.

use rusqlite::types::ValueRef;
use rusqlite::{params, StatementStatus};

use super::*;
use crate::storage::Storage;

/// Generous for one memory: its filters, one key lookup and the projection.
/// Reading a few hundred vectors again for each memory exceeds it.
const MAX_VM_STEPS_PER_MEMORY: i64 = 200;

/// Odd slots from 3 on each break one eligibility rule.
fn is_eligible(id: MemoryId, model: Option<&str>) -> bool {
    match id % 20 {
        5 => model.is_none(),
        3 | 7 | 9 | 11 | 13 | 15 | 17 | 19 => false,
        _ => true,
    }
}

fn insert_memory(conn: &Connection, id: MemoryId) {
    const PAST: &str = "2000-01-01T00:00:00+00:00";
    let slot = id % 20;
    conn.prepare_cached(
        "INSERT INTO memories (id, content, workspace, has_embedding, lifecycle_state,
                               memory_type, valid_to, expires_at)
         VALUES (?1, 'growth', ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .unwrap()
    .execute(params![
        id,
        if id % 10 == 0 { "minor" } else { "major" },
        slot != 11,
        if slot == 13 { "archived" } else { "active" },
        if slot == 15 {
            "transcript_chunk"
        } else {
            "note"
        },
        (slot == 17).then_some(PAST),
        (slot == 19).then_some(PAST),
    ])
    .unwrap();
}

fn insert_vector(conn: &Connection, id: MemoryId) {
    let (model, dimensions, bytes) = match id % 20 {
        3 => return, // Flagged as embedded, but the vector is missing.
        5 => ("other", 2, 8),
        7 => ("m", 3, 12),
        9 => ("m", 2, 4), // Shorter than its dimension.
        _ => ("m", 2, 8),
    };
    conn.prepare_cached(
        "INSERT INTO embeddings (memory_id, embedding, model, dimensions)
         VALUES (?1, zeroblob(?2), ?3, ?4)",
    )
    .unwrap()
    .execute(params![id, bytes, model, dimensions])
    .unwrap();
}

/// How many vectors the planner believes exist.
fn estimated_vectors(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1 WHERE tbl = 'embeddings'",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

/// Run `scan` to the end. Returns the sorted IDs that carry a vector, the
/// full-scan steps and the virtual machine steps.
fn run(conn: &Connection, scan: &VectorScan) -> (Vec<MemoryId>, i64, i64) {
    let mut stmt = conn.prepare(&scan.sql).unwrap();
    let mut ids = Vec::new();
    {
        let mut rows = stmt.query(scan.param_refs().as_slice()).unwrap();
        while let Some(row) = rows.next().unwrap() {
            // The scan may return a memory without a valid vector as NULL.
            if matches!(row.get_ref("current_vector").unwrap(), ValueRef::Blob(_)) {
                ids.push(row.get("id").unwrap());
            }
        }
    }
    ids.sort_unstable();
    (
        ids,
        i64::from(stmt.get_status(StatementStatus::FullscanStep)),
        i64::from(stmt.get_status(StatementStatus::VmStep)),
    )
}

/// Run an eligibility probe. Returns its count, the full-scan steps and the
/// virtual machine steps.
fn run_probe(conn: &Connection, probe: &VectorScan) -> (i64, i64, i64) {
    let mut stmt = conn.prepare(&probe.sql).unwrap();
    let count = stmt
        .query_row(probe.param_refs().as_slice(), |row| row.get(0))
        .unwrap();
    (
        count,
        i64::from(stmt.get_status(StatementStatus::FullscanStep)),
        i64::from(stmt.get_status(StatementStatus::VmStep)),
    )
}

fn assert_linear_scans(conn: &Connection, total: i64, context: &str) {
    let values = [1.0, 0.0];
    let everywhere = SearchOptions::default();
    let minor = SearchOptions {
        workspace: Some("minor".to_string()),
        ..Default::default()
    };
    // Step 7 visits every eligibility slot.
    let candidates: Vec<MemoryId> = (1..=total).step_by(7).collect();
    for (name, columns, ids, model, options) in [
        ("all", RANKING_COLUMNS, None, Some("m"), &everywhere),
        ("any model", RANKING_COLUMNS, None, None, &everywhere),
        (
            "boosted",
            BOOSTED_RANKING_COLUMNS,
            None,
            Some("m"),
            &everywhere,
        ),
        ("workspace", RANKING_COLUMNS, None, Some("m"), &minor),
        (
            "candidates",
            RANKING_COLUMNS,
            Some(candidates.as_slice()),
            Some("m"),
            &everywhere,
        ),
    ] {
        let query = QueryVector {
            values: &values,
            model,
        };
        let expected: Vec<MemoryId> = ids
            .map_or_else(|| (1..=total).collect(), <[MemoryId]>::to_vec)
            .into_iter()
            .filter(|&id| is_eligible(id, model))
            .filter(|id| options.workspace.is_none() || id % 10 == 0)
            .collect();
        let scan = build_vector_scan(columns, ids, query, options).unwrap();
        let (found, fullscan_steps, vm_steps) = run(conn, &scan);

        let context = format!("{context}, {name}: {fullscan_steps} scan, {vm_steps} VM steps");
        assert!(!expected.is_empty(), "{context}");
        assert_eq!(found, expected, "{context}");
        // One pass over the memories at most. A pass over the vectors for each
        // memory multiplies this count, even when an index selects the memories.
        assert!(fullscan_steps <= total, "{context}");
        assert!(vm_steps <= total * MAX_VM_STEPS_PER_MEMORY, "{context}");

        if ids.is_none() {
            let counted = count_eligible(conn, query, options, total as usize).unwrap();
            assert_eq!(counted, expected.len(), "{context}");

            let sampled = expected
                .iter()
                .filter(|id| candidates.binary_search(id).is_ok())
                .count();
            // Each probe may visit its own input once: every memory, or the sample.
            for (name, probe, visited, eligible) in [
                (
                    "count",
                    build_eligible_probe(query, options, HNSW_MAX_CANDIDATES),
                    total,
                    expected.len().min(HNSW_MAX_CANDIDATES),
                ),
                (
                    "sample",
                    build_sample_probe(&candidates, query, options),
                    candidates.len() as i64,
                    sampled,
                ),
            ] {
                let (counted, fullscan_steps, vm_steps) = run_probe(conn, &probe.unwrap());
                let context =
                    format!("{context}; {name} probe: {fullscan_steps} scan, {vm_steps} VM steps");
                assert!(eligible > 0, "{context}");
                assert_eq!(counted, eligible as i64, "{context}");
                assert!(fullscan_steps <= visited, "{context}");
                assert!(vm_steps <= visited * MAX_VM_STEPS_PER_MEMORY, "{context}");
            }
        }
    }
}

#[test]
fn vector_growth_after_analyze_keeps_the_scan_linear() {
    for total in [250_i64, 1000] {
        // Either only the vectors grew after the analysis, or both tables did.
        for analyzed_memories in [total, 1] {
            let storage = Storage::open_in_memory().unwrap();
            let conn = storage.connection();
            for id in 1..=analyzed_memories {
                insert_memory(&conn, id);
            }
            insert_vector(&conn, 1);
            conn.execute_batch("ANALYZE").unwrap();
            for id in analyzed_memories + 1..=total {
                insert_memory(&conn, id);
            }
            for id in 2..=total {
                insert_vector(&conn, id);
            }

            let context = format!("{total} memories, {analyzed_memories} analyzed");
            assert_eq!(estimated_vectors(&conn), 1, "{context}: not stale");
            assert_linear_scans(&conn, total, &format!("{context}, stale"));

            conn.execute_batch("ANALYZE").unwrap();
            let stored: i64 = conn
                .query_row("SELECT COUNT(*) FROM embeddings", [], |row| row.get(0))
                .unwrap();
            assert_eq!(estimated_vectors(&conn), stored, "{context}: not fresh");
            assert_linear_scans(&conn, total, &format!("{context}, fresh"));
        }
    }
}
