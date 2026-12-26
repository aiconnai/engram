//! Opt-in diagnostics for the synthetic 10K corpus. Keep tracing and fixed
//! iteration measurements entirely outside Criterion's timed loops.
use std::sync::{Arc, Mutex};

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use rusqlite::StatementStatus;

use super::*;

/// Trace one hybrid call, then time the public search paths independently.
pub(super) fn record(
    output: &Path,
    storage: &Storage,
    query: &str,
    embedding: &[f32],
    config: &SearchConfig,
) {
    let file = fs::File::create_new(output).unwrap();
    let mut conn = storage.connection();
    let statements = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&statements);
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(move |event: TraceEvent<'_>| {
            if let TraceEvent::Profile(stmt, _) = event {
                let sql = stmt.sql();
                let kind = if sql.contains("FROM memories_fts fts") {
                    "bm25"
                } else if sql.contains("AS current_vector") {
                    "vector"
                } else if sql.contains("FROM memories m WHERE m.id IN") {
                    "payload"
                } else if sql.contains("FROM memory_tags mt") {
                    "tags"
                } else {
                    return;
                };
                captured.lock().unwrap().push((
                    kind,
                    stmt.get_status(StatementStatus::VmStep),
                    stmt.expanded_sql(),
                ));
            }
        }),
    )
    .unwrap();

    let run = |conn: &rusqlite::Connection, strategy, limit, min_score| {
        let options = SearchOptions {
            strategy: Some(strategy),
            limit: Some(limit),
            min_score,
            ..Default::default()
        };
        black_box(hybrid_search(conn, query, Some(embedding), &options, config).unwrap()).len()
    };
    let hits = run(&conn, SearchStrategy::Hybrid, 10, None);
    conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    assert_eq!(hits, 10);
    let mut plans = Vec::new();
    for (kind, steps, sql) in statements.lock().unwrap().iter() {
        let plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", sql.as_ref().unwrap()))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        plans.push(json!({"phase": kind, "vm_steps": steps, "plan": plan}));
    }

    // KeywordOnly requests 2 * limit from FTS. SemanticOnly needs the full
    // pre-fusion window with a zero cutoff. Rotate to balance order effects.
    let cases = [
        ("hybrid", SearchStrategy::Hybrid, 10, None),
        ("keyword", SearchStrategy::KeywordOnly, 10, None),
        ("semantic", SearchStrategy::SemanticOnly, 20, Some(0.0)),
    ];
    const ITERATIONS: usize = 11;
    let mut samples = Vec::new();
    for block in 0..=12 {
        for offset in 0..cases.len() {
            let (name, strategy, limit, min_score) = cases[(block + offset) % cases.len()];
            let start = Instant::now();
            for _ in 0..ITERATIONS {
                assert_eq!(run(&conn, strategy, limit, min_score), limit as usize);
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / ITERATIONS as f64;
            if block != 0 {
                samples.push(json!({"case": name, "block": block, "ms": ms}));
            }
        }
    }
    serde_json::to_writer_pretty(
        file,
        &json!({
            "dimensions": embedding.len(), "iterations": ITERATIONS,
            "statements":plans, "samples":samples
        }),
    )
    .unwrap();
}
