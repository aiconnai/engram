//! Tied vectors must keep the scan order of the scalar query, whichever index
//! the planner prefers before or after `ANALYZE`.

use rusqlite::Connection;
use serde_json::json;

use super::hybrid_search_for_model;
use crate::search::SearchConfig;
use crate::storage::Storage;
use crate::types::{MemoryId, SearchOptions, SearchStrategy};

/// The ranking query of 6ec3d717 for the filters used below, spelled out so it
/// cannot follow a change in production. It has no ORDER BY on purpose: the
/// order in which SQLite visits the rows is the tie-break under test.
const SCALAR_SCAN: &str = "SELECT m.id,
        (SELECT e.embedding FROM embeddings e WHERE e.memory_id = m.id
         AND (?1 IS NULL OR e.model = ?1)
         AND e.dimensions = ?2 AND length(e.embedding) = 4*e.dimensions
        ) AS current_vector
    FROM memories m
    WHERE m.valid_to IS NULL AND m.has_embedding = 1
      AND (m.expires_at IS NULL OR m.expires_at > ?3)
      AND m.memory_type != 'transcript_chunk'
      AND (m.lifecycle_state IS NULL OR m.lifecycle_state != 'archived')
      AND (m.workspace = ? AND m.memory_type = ? AND m.importance >= ?)
      AND m.workspace IN (?, ?)";

/// 1500 memories sharing one vector. Workspace, date, scope, importance and type
/// vary independently, so the workspace indexes visit them in different orders.
fn seed_ties(conn: &Connection) {
    conn.execute_batch(
        "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM s WHERE i < 1500)
         INSERT INTO memories
             (id, content, workspace, created_at, scope_type, scope_id,
              importance, memory_type, has_embedding)
         SELECT i, 'test', 'a' || ((i*77 + i/7) % 30),
             datetime(1560000000 + ((i*473) % 8131), 'unixepoch'),
             CASE WHEN i%5 = 0 THEN 'global' ELSE 'user' END,
             CASE WHEN i%5 = 0 THEN NULL ELSE 'u' || (i%11) END,
             (i%5) * 0.1,
             CASE WHEN (i*31 + i/13) % 2 = 0 THEN 'todo' ELSE 'note' END, 1
         FROM s;
         INSERT INTO embeddings (memory_id, embedding, model, dimensions)
         SELECT id, x'0000803F00000000', 'm', 2 FROM memories;",
    )
    .unwrap();
}

/// Eligible IDs in the order the scalar query visits them.
fn scalar_order(conn: &Connection) -> Vec<MemoryId> {
    let params = (
        "m",
        2,
        "2026-01-01T00:00:00+00:00",
        "a0",
        "note",
        0.2,
        "a0",
        "a1",
    );
    let mut stmt = conn.prepare(SCALAR_SCAN).unwrap();
    let rows = stmt
        .query_map(params, |row| {
            let vector: Option<Vec<u8>> = row.get(1)?;
            Ok((row.get(0)?, vector))
        })
        .unwrap();
    rows.map(Result::unwrap)
        .filter_map(|(id, vector)| vector.map(|_| id))
        .collect()
}

/// Final score of the tied vector at `rank`, its 1-based position in the whole
/// scalar order. The default weight and RRF constant are spelled out so the
/// reference cannot follow a change in the fusion code or its configuration.
fn reference_score(strategy: SearchStrategy, rank: usize) -> f32 {
    match strategy {
        SearchStrategy::SemanticOnly => 1.0,
        // Nothing matches the text, so only the semantic side contributes.
        SearchStrategy::Hybrid => 0.6 / (60.0 + rank as f32),
        SearchStrategy::KeywordOnly => unreachable!("the test ranks vectors only"),
    }
}

#[test]
fn ties_follow_the_scalar_scan_before_and_after_analyze() {
    let storage = Storage::open_in_memory().unwrap();
    let conn = storage.connection();
    seed_ties(&conn);

    for analyzed in [false, true] {
        if analyzed {
            conn.execute_batch("ANALYZE").unwrap();
        }
        let expected = scalar_order(&conn);
        assert_eq!(expected.len(), 60, "analyzed {analyzed}");
        assert!(
            expected.windows(2).any(|pair| pair[0] > pair[1]),
            "in ID order the corpus could not expose a changed tie-break"
        );

        for strategy in [SearchStrategy::SemanticOnly, SearchStrategy::Hybrid] {
            // First item, two pages, the whole set, and a page past its end.
            for (limit, offset) in [(1, 0), (5, 0), (5, 5), (60, 0), (10, 55)] {
                let options = SearchOptions {
                    strategy: Some(strategy),
                    limit: Some(limit),
                    offset: Some(offset),
                    workspaces: Some(vec!["a0".to_string(), "a1".to_string()]),
                    filter: Some(json!({"AND": [
                        {"workspace": {"eq": "a0"}},
                        {"memory_type": {"eq": "note"}},
                        {"importance": {"gte": 0.2}}
                    ]})),
                    ..Default::default()
                };
                let hits = hybrid_search_for_model(
                    &conn,
                    "unmatched",
                    Some(&[1.0, 0.0]),
                    &options,
                    &SearchConfig::default(),
                    None,
                    Some("m"),
                )
                .unwrap();

                let case = format!("analyzed {analyzed}, {strategy:?}, {limit} from {offset}");
                // Only tied vectors may rank: no lexical match can hide the order.
                for hit in &hits {
                    let scores = (hit.match_info.semantic_score, hit.match_info.keyword_score);
                    assert_eq!(scores, (Some(1.0), None), "{case}");
                }
                let actual: Vec<(MemoryId, u32)> = hits
                    .iter()
                    .map(|hit| (hit.memory.id, hit.score.to_bits()))
                    .collect();
                // Number the whole order before cutting the page: a later page
                // must keep its global ranks.
                let page: Vec<(MemoryId, u32)> = expected
                    .iter()
                    .zip(1..)
                    .skip(offset as usize)
                    .take(limit as usize)
                    .map(|(&id, rank)| (id, reference_score(strategy, rank).to_bits()))
                    .collect();
                assert_eq!(actual, page, "{case}");
            }
        }
    }
}

/// Both lists contribute, but lexical ties and distinct vector scores visit
/// the same IDs in different orders. Compare each page at its own RRF window.
fn lexical_ties(conn: &Connection) -> Vec<(MemoryId, f32)> {
    let mut stmt = conn
        .prepare(
            "SELECT m.id, bm25(memories_fts) FROM memories_fts fts
             JOIN memories m ON fts.rowid = m.id WHERE memories_fts MATCH 'needle'
             ORDER BY bm25(memories_fts)",
        )
        .unwrap();
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn both_ranks_keep_their_scores_across_pages() {
    let storage = Storage::open_in_memory().unwrap();
    let conn = storage.connection();
    conn.execute_batch(
        "INSERT INTO memories (id, content, has_embedding) VALUES
          (1, 'needle', 1), (2, 'needle', 1), (3, 'needle', 1);
         INSERT INTO embeddings (memory_id, embedding, model, dimensions) VALUES
          (1, x'000000000000803F', 'm', 2),
          (2, x'0000803F0000803F', 'm', 2),
          (3, x'0000803F00000000', 'm', 2);",
    )
    .unwrap();
    for analyze in [false, true] {
        if analyze {
            conn.execute_batch("ANALYZE").unwrap();
        }
        let lexical = lexical_ties(&conn);
        assert_eq!(lexical.len(), 3);
        let mut expected = Vec::new();
        for (i, (id, raw)) in lexical.into_iter().enumerate() {
            let score = 0.4_f32 / (61.0 + i as f32) + 0.6_f32 / (64.0 - id as f32);
            let keyword = 0.5 + 0.5 * (raw.abs() / (1.0 + raw.abs()));
            let vector = [0.0, 1.0 / 2.0_f32.sqrt(), 1.0][id as usize - 1];
            expected.push((
                id,
                score.to_bits(),
                Some(keyword.to_bits()),
                Some(vector.to_bits()),
            ));
        }
        expected.sort_by_key(|&(id, score, _, _)| (std::cmp::Reverse(score), id));
        for (limit, offset) in [(3, 0), (2, 0), (1, 1), (1, 2)] {
            let options = SearchOptions {
                strategy: Some(SearchStrategy::Hybrid),
                limit: Some(limit),
                offset: Some(offset),
                explain: true,
                ..Default::default()
            };
            let hits = hybrid_search_for_model(
                &conn,
                "needle",
                Some(&[1.0, 0.0]),
                &options,
                &SearchConfig::default(),
                None,
                Some("m"),
            )
            .unwrap();
            let actual: Vec<_> = hits
                .iter()
                .map(|hit| {
                    assert_eq!(hit.match_info.matched_terms, ["needle"]);
                    (
                        hit.memory.id,
                        hit.score.to_bits(),
                        hit.match_info.keyword_score.map(f32::to_bits),
                        hit.match_info.semantic_score.map(f32::to_bits),
                    )
                })
                .collect();
            assert_eq!(actual, expected[offset as usize..(offset + limit) as usize]);
        }
    }
}

/// Pagination with both BM25 and cosine ties must respect the real
/// `2 * (limit + offset)` per-side RRF fusion window before and after `ANALYZE`.
#[test]
fn rrf_fusion_window_truncates_tied_candidates_across_pages() {
    const QUERY_VECTOR: [f32; 2] = [1.0, 0.0];
    const PAGES: [(i64, i64); 6] = [(1, 0), (2, 0), (3, 0), (2, 1), (3, 2), (4, 2)];

    let storage = Storage::open_in_memory().unwrap();
    let conn = storage.connection();
    // 5 lexical-only (1..=5), 1 semantic-only (6), and 16 dual-tied (7..=22):
    // 21 lexical-tied, 17 semantic-tied, 16 tied on both sides, 22 total —
    // all strictly larger than the widest fusion window (2 * (4 + 2) = 12).
    conn.execute_batch(
        "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 22)
         INSERT INTO memories (id, content, has_embedding)
         SELECT i,
             CASE WHEN i = 6 THEN 'other' ELSE 'needle' END,
             CASE WHEN i <= 5 THEN 0 ELSE 1 END
         FROM s;
         INSERT INTO embeddings (memory_id, embedding, model, dimensions)
         SELECT id, x'0000803F00000000', 'm', 2
         FROM memories
         WHERE has_embedding = 1;",
    )
    .unwrap();

    let mut before = Vec::new();
    for analyzed in [false, true] {
        if analyzed {
            conn.execute_batch("ANALYZE").unwrap();
        }
        let lexical = lexical_ties(&conn);
        let raw = lexical[0].1;
        assert_eq!(lexical.len(), 21);
        assert!(lexical.iter().all(|&(_, v)| v.to_bits() == raw.to_bits()));
        let keyword = 0.5 + 0.5 * (raw.abs() / (1.0 + raw.abs()));
        // Every eligible vector equals the query. Keep the scalar scan's tie order.
        let semantic: Vec<MemoryId> = conn
            .prepare(
                "SELECT m.id FROM memories m WHERE m.valid_to IS NULL
                AND m.has_embedding = 1 AND (m.expires_at IS NULL OR m.expires_at > ?1)
                AND m.memory_type != 'transcript_chunk'
                AND (m.lifecycle_state IS NULL OR m.lifecycle_state != 'archived')",
            )
            .unwrap()
            .query_map(["2026-01-01T00:00:00+00:00"], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(semantic.len(), 17);

        // Rank against complete lists, applying the cutoff to each contribution
        // independently. An ID outside one window can still appear via the other.
        let page = |window: usize, offset: usize, limit: usize| {
            let mut ranked = Vec::new();
            for id in 1..=22 {
                let kw = lexical.iter().take(window).position(|&(key, _)| key == id);
                let sem = semantic.iter().take(window).position(|&key| key == id);
                if kw.is_none() && sem.is_none() {
                    continue;
                }
                let score = kw.map_or(0.0_f32, |i| 0.4 / (61.0 + i as f32))
                    + sem.map_or(0.0_f32, |i| 0.6 / (61.0 + i as f32));
                ranked.push((
                    id,
                    score.to_bits(),
                    kw.map(|_| keyword.to_bits()),
                    sem.map(|_| 1.0_f32.to_bits()),
                ));
            }
            ranked.sort_by_key(|&(id, score, _, _)| (std::cmp::Reverse(score), id));
            ranked[offset..offset + limit].to_vec()
        };

        let mut affected = false;
        let mut pages = Vec::new();
        for (limit, offset) in PAGES {
            let options = SearchOptions {
                strategy: Some(SearchStrategy::Hybrid),
                limit: Some(limit),
                offset: Some(offset),
                explain: true,
                ..Default::default()
            };
            let hits = hybrid_search_for_model(
                &conn,
                "needle",
                Some(&QUERY_VECTOR),
                &options,
                &SearchConfig::default(),
                None,
                Some("m"),
            )
            .unwrap();
            let (limit, offset) = (limit as usize, offset as usize);
            let window = 2 * (limit + offset);
            assert!(window < lexical.len() && window < semantic.len());
            let expected = page(window, offset, limit);
            let unbounded = page(usize::MAX, offset, limit);
            affected |= expected
                .iter()
                .any(|hit| !unbounded.iter().any(|other| other.0 == hit.0));
            let actual: Vec<_> = hits
                .iter()
                .map(|hit| {
                    let info = &hit.match_info;
                    if info.keyword_score.is_some() {
                        assert_eq!(info.matched_terms, ["needle"]);
                    } else {
                        assert!(info.matched_terms.is_empty());
                    }
                    (
                        hit.memory.id,
                        hit.score.to_bits(),
                        info.keyword_score.map(f32::to_bits),
                        info.semantic_score.map(f32::to_bits),
                    )
                })
                .collect();
            assert_eq!(
                actual, expected,
                "analyzed={analyzed}, window={window}, offset={offset}"
            );
            pages.push(actual);
        }
        if analyzed {
            assert_eq!(before, pages);
        } else {
            before = pages;
        }
        assert!(
            affected,
            "a missing per-side cutoff must change a visible page"
        );
    }
}
