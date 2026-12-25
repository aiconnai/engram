//! Keeps the in-memory HNSW index consistent with SQLite.
//!
//! Memories leave the searchable set through many paths: soft delete, TTL
//! expiry, supersede / merge / consolidation (`valid_to`), garbage collection
//! (hard `DELETE`) and content replacement (`has_embedding` reset until the
//! re-embedding job completes). Wiring a removal call into each of them is
//! fragile, so the database is the single source of truth and this module
//! reconciles the index against it: any indexed id that is no longer a live,
//! embedded, unexpired memory is tombstoned, then dead nodes are compacted away
//! once they exceed a bounded share of the graph.
//!
//! Search itself already re-validates every candidate against SQLite (see the
//! hydration step in `hybrid.rs`), so a not-yet-reconciled entry can only waste
//! a candidate slot, never surface a deleted memory.

use chrono::Utc;
use rusqlite::{params_from_iter, Connection};
use std::collections::HashSet;

use crate::error::Result;
use crate::search::hnsw::HnswIndex;

/// Do not rebuild the graph for fewer dead nodes than this.
pub const HNSW_COMPACT_MIN_TOMBSTONES: usize = 64;
/// Rebuild the graph once dead nodes reach this share of all nodes.
pub const HNSW_COMPACT_MAX_TOMBSTONE_RATIO: f32 = 0.25;

/// Ids checked per SQL statement (well below SQLite's variable limit).
const RECONCILE_CHUNK: usize = 500;

/// Outcome of one [`sync_hnsw_with_db`] pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HnswSyncReport {
    /// Stale entries tombstoned because the memory is gone, expired,
    /// superseded or awaiting a fresh embedding.
    pub removed: usize,
    /// Whether the graph was rebuilt to drop tombstoned nodes.
    pub compacted: bool,
}

/// Tombstone every indexed id that is not a live, embedded, unexpired memory.
/// Returns how many entries were removed.
pub fn reconcile_hnsw_with_db(conn: &Connection, hnsw: &mut HnswIndex<i64>) -> Result<usize> {
    reconcile_hnsw_internal(conn, hnsw, None)
}

/// Tombstone every indexed id that does not have a live, unexpired memory backed
/// by an embedding matching `model` and `hnsw.config().dim`.
pub fn reconcile_hnsw_for_model(
    conn: &Connection,
    hnsw: &mut HnswIndex<i64>,
    model: &str,
) -> Result<usize> {
    reconcile_hnsw_internal(conn, hnsw, Some(model))
}

fn reconcile_hnsw_internal(
    conn: &Connection,
    hnsw: &mut HnswIndex<i64>,
    model: Option<&str>,
) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let dim = hnsw.config().dim as i64;
    let indexed = hnsw.live_ids();
    let mut removed = 0;

    for chunk in indexed.chunks(RECONCILE_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let (sql, mut args): (String, Vec<rusqlite::types::Value>) = match model {
            Some(model_name) => (
                format!(
                    "SELECT m.id FROM memories m
                     INNER JOIN embeddings e ON e.memory_id = m.id
                     WHERE m.valid_to IS NULL AND m.has_embedding = 1
                       AND (m.expires_at IS NULL OR m.expires_at > ?)
                       AND e.model = ? AND e.dimensions = ?
                       AND m.id IN ({placeholders})"
                ),
                {
                    let mut v = Vec::with_capacity(chunk.len() + 3);
                    v.push(now.clone().into());
                    v.push(model_name.to_string().into());
                    v.push(dim.into());
                    v
                },
            ),
            None => (
                format!(
                    "SELECT id FROM memories
                     WHERE valid_to IS NULL AND has_embedding = 1
                       AND (expires_at IS NULL OR expires_at > ?)
                       AND id IN ({placeholders})"
                ),
                {
                    let mut v = Vec::with_capacity(chunk.len() + 1);
                    v.push(now.clone().into());
                    v
                },
            ),
        };
        args.extend(chunk.iter().map(|id| (*id).into()));

        let mut stmt = conn.prepare(&sql)?;
        let live: HashSet<i64> = stmt
            .query_map(params_from_iter(args), |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?;

        for id in chunk {
            if !live.contains(id) && hnsw.remove(id) {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Reconcile the index with the database, then compact if tombstones piled up.
///
/// Lock order for callers: storage connection first, then the index write lock.
pub fn sync_hnsw_with_db(conn: &Connection, hnsw: &mut HnswIndex<i64>) -> Result<HnswSyncReport> {
    let removed = reconcile_hnsw_with_db(conn, hnsw)?;
    let compacted = hnsw.compact_if_needed(
        HNSW_COMPACT_MIN_TOMBSTONES,
        HNSW_COMPACT_MAX_TOMBSTONE_RATIO,
    );
    Ok(HnswSyncReport { removed, compacted })
}

/// Model-scoped variant of [`sync_hnsw_with_db`].
pub fn sync_hnsw_for_model(
    conn: &Connection,
    hnsw: &mut HnswIndex<i64>,
    model: &str,
) -> Result<HnswSyncReport> {
    let removed = reconcile_hnsw_for_model(conn, hnsw, model)?;
    let compacted = hnsw.compact_if_needed(
        HNSW_COMPACT_MIN_TOMBSTONES,
        HNSW_COMPACT_MAX_TOMBSTONE_RATIO,
    );
    Ok(HnswSyncReport { removed, compacted })
}

/// A completed job changes semantic search even with HNSW disabled. Invalidate
/// after graph publication, including misses that never contained this ID.
pub fn publish_drained_embedding(
    storage: &crate::storage::Storage,
    hnsw: Option<&parking_lot::RwLock<HnswIndex<i64>>>,
    cache: &super::SearchResultCache,
    model: &str,
    id: i64,
) {
    if let Some(index) = hnsw {
        refresh_hnsw_ids_logged(storage, index, model, &[id]);
    }
    let workspace = storage.with_connection(|conn| {
        Ok(
            conn.query_row("SELECT workspace FROM memories WHERE id=?", [id], |row| {
                row.get::<_, String>(0)
            })?,
        )
    });
    match workspace {
        Ok(ws) => cache.invalidate_for_workspace(Some(&ws)),
        Err(_) => cache.invalidate_all(),
    };
}

/// Treat post-commit callbacks as notifications, not as authoritative vector
/// bytes. A garden rewrite and a drain may commit in either order and deliver
/// callbacks in the opposite order. Serialize the current SQLite snapshot and
/// publication under the same Storage lock (storage -> index).
pub fn refresh_hnsw_ids_logged(
    storage: &crate::storage::Storage,
    hnsw: &parking_lot::RwLock<HnswIndex<i64>>,
    model: &str,
    ids: &[i64],
) {
    let result = storage.with_connection(|conn| {
        let snapshot = conn.unchecked_transaction()?;
        let now = Utc::now().to_rfc3339();
        let mut index = hnsw.write();
        let dim = index.config().dim;
        let mut eligible = snapshot.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM memories m JOIN embeddings e ON e.memory_id=m.id
             WHERE m.id=?1 AND m.valid_to IS NULL AND m.has_embedding=1
             AND (m.expires_at IS NULL OR m.expires_at > ?2)
             AND e.model=?3 AND e.dimensions=?4)",
        )?;
        for &id in ids {
            let live: bool =
                eligible.query_row(rusqlite::params![id, now, model, dim], |row| row.get(0))?;
            if live {
                if let Some(vector) = crate::embedding::get_embedding(&snapshot, id)? {
                    if vector.iter().all(|v| v.is_finite()) {
                        index.insert_if_changed(id, &vector);
                        continue;
                    }
                }
            }
            index.remove(&id);
        }
        index.compact_if_needed(
            HNSW_COMPACT_MIN_TOMBSTONES,
            HNSW_COMPACT_MAX_TOMBSTONE_RATIO,
        );
        Ok(())
    });
    if let Err(e) = result {
        tracing::warn!(error = %crate::observability::redact::redacted(&e), "HNSW refresh failed");
    }
}

/// Background-task entry point: sync the shared index under the storage lock
/// (lock order storage -> index) and log the outcome. Errors are logged, never
/// propagated, so a failing sync cannot stop the calling maintenance loop.
pub fn sync_hnsw_logged(
    storage: &crate::storage::Storage,
    hnsw: &parking_lot::RwLock<HnswIndex<i64>>,
) -> Option<HnswSyncReport> {
    match storage.with_connection(|conn| sync_hnsw_with_db(conn, &mut hnsw.write())) {
        Ok(report) => {
            if report.removed > 0 || report.compacted {
                tracing::info!(
                    removed = report.removed,
                    compacted = report.compacted,
                    "HNSW index reconciled with the database"
                );
            }
            Some(report)
        }
        Err(e) => {
            tracing::warn!(
                error = %crate::observability::redact::redacted(&e),
                "HNSW index reconciliation failed"
            );
            None
        }
    }
}

/// Model-scoped background entry point for [`sync_hnsw_for_model`].
pub fn sync_hnsw_for_model_logged(
    storage: &crate::storage::Storage,
    hnsw: &parking_lot::RwLock<HnswIndex<i64>>,
    model: &str,
) -> Option<HnswSyncReport> {
    match storage.with_connection(|conn| sync_hnsw_for_model(conn, &mut hnsw.write(), model)) {
        Ok(report) => {
            if report.removed > 0 || report.compacted {
                tracing::info!(
                    model = %model,
                    removed = report.removed,
                    compacted = report.compacted,
                    "HNSW index reconciled with the database"
                );
            }
            Some(report)
        }
        Err(e) => {
            tracing::warn!(
                model = %model,
                error = %crate::observability::redact::redacted(&e),
                "HNSW index reconciliation failed"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedding::{enqueue_embedding_job, persist_computed_embedding};
    use crate::search::hnsw::HnswConfig;
    use crate::search::VectorMetric;
    use crate::storage::queries::{cleanup_expired_memories, create_memory};
    use crate::storage::Storage;
    use crate::types::{CreateMemoryInput, MemoryTier, MemoryType};

    const DIM: usize = 4;

    fn new_index() -> HnswIndex<i64> {
        HnswIndex::new(HnswConfig::new(DIM, VectorMetric::Cosine))
    }

    fn vector(seed: usize) -> Vec<f32> {
        let mut v = vec![0.1; DIM];
        v[seed % DIM] = 1.0;
        v
    }

    /// Create an embedded memory (row + `has_embedding`) and index its vector.
    fn embedded_memory(
        conn: &Connection,
        hnsw: &mut HnswIndex<i64>,
        content: &str,
        ttl_seconds: Option<i64>,
    ) -> i64 {
        let input = CreateMemoryInput {
            content: content.to_string(),
            memory_type: MemoryType::Todo,
            tags: vec![],
            metadata: Default::default(),
            importance: None,
            scope: Default::default(),
            workspace: None,
            tier: if ttl_seconds.is_some() {
                MemoryTier::Daily
            } else {
                MemoryTier::Permanent
            },
            defer_embedding: true,
            ttl_seconds,
            dedup_mode: Default::default(),
            dedup_threshold: None,
            event_time: None,
            event_duration_seconds: None,
            trigger_pattern: None,
            summary_of_id: None,
            media_url: None,
        };
        let id = create_memory(conn, &input).expect("create").id;
        enqueue_embedding_job(conn, id).expect("enqueue");
        let embedding = vector(id as usize);
        assert!(
            persist_computed_embedding(conn, id, content, &embedding, "test").expect("persist")
        );
        hnsw.insert(id, &embedding);
        id
    }

    #[test]
    fn reconcile_keeps_live_memories() {
        let storage = Storage::open_in_memory().unwrap();
        let mut hnsw = new_index();
        let id = storage
            .with_connection(|conn| Ok(embedded_memory(conn, &mut hnsw, "keep me", None)))
            .unwrap();
        let report = storage
            .with_connection(|conn| sync_hnsw_with_db(conn, &mut hnsw))
            .unwrap();
        assert_eq!(report, HnswSyncReport::default());
        assert!(hnsw.contains(&id));
    }

    #[test]
    fn expiry_cleanup_is_reflected_in_the_index() {
        let storage = Storage::open_in_memory().unwrap();
        let mut hnsw = new_index();
        let (keep, expire) = storage
            .with_connection(|conn| {
                let keep = embedded_memory(conn, &mut hnsw, "long lived", None);
                let expire = embedded_memory(conn, &mut hnsw, "short lived", Some(3600));
                conn.execute(
                    "UPDATE memories SET expires_at = '2000-01-01T00:00:00+00:00' WHERE id = ?",
                    [expire],
                )?;
                Ok((keep, expire))
            })
            .unwrap();
        storage.with_transaction(cleanup_expired_memories).unwrap();

        let report = storage
            .with_connection(|conn| sync_hnsw_with_db(conn, &mut hnsw))
            .unwrap();
        assert_eq!(report.removed, 1);
        assert!(hnsw.contains(&keep));
        assert!(!hnsw.contains(&expire));
    }

    #[test]
    fn superseded_hard_deleted_and_content_replaced_memories_leave_the_index() {
        let storage = Storage::open_in_memory().unwrap();
        let mut hnsw = new_index();
        let (keep, superseded, purged, replaced) = storage
            .with_connection(|conn| {
                let keep = embedded_memory(conn, &mut hnsw, "stays", None);
                let superseded = embedded_memory(conn, &mut hnsw, "old version", None);
                let purged = embedded_memory(conn, &mut hnsw, "garbage collected", None);
                let replaced = embedded_memory(conn, &mut hnsw, "rewritten by compression", None);
                // Supersede / merge / consolidation close the row (valid_to).
                conn.execute(
                    "UPDATE memories SET valid_to = '2020-01-01T00:00:00+00:00' WHERE id = ?",
                    [superseded],
                )?;
                // Gardening hard-deletes.
                conn.execute("DELETE FROM memories WHERE id = ?", [purged])?;
                // Content replacement clears has_embedding until re-embedded.
                conn.execute(
                    "UPDATE memories SET has_embedding = 0 WHERE id = ?",
                    [replaced],
                )?;
                Ok((keep, superseded, purged, replaced))
            })
            .unwrap();

        let report = storage
            .with_connection(|conn| sync_hnsw_with_db(conn, &mut hnsw))
            .unwrap();
        assert_eq!(report.removed, 3);
        assert!(hnsw.contains(&keep));
        for gone in [superseded, purged, replaced] {
            assert!(
                !hnsw.contains(&gone),
                "memory {gone} should leave the index"
            );
        }
    }

    #[test]
    fn compaction_runs_only_past_the_tombstone_threshold() {
        let mut hnsw = new_index();
        for id in 0..100_i64 {
            hnsw.insert(id, &vector(id as usize));
        }
        for id in 0..10_i64 {
            hnsw.remove(&id);
        }
        // 10 dead of 100 nodes: below the ratio, nothing to do.
        assert!(!hnsw.compact_if_needed(5, 0.25));
        assert_eq!(hnsw.tombstone_count(), 10);

        for id in 10..30_i64 {
            hnsw.remove(&id);
        }
        // 30 dead of 100: over the ratio but under the absolute floor.
        assert!(!hnsw.compact_if_needed(64, 0.25));
        // Over both: rebuilt without the dead nodes, live set preserved.
        assert!(hnsw.compact_if_needed(5, 0.25));
        assert_eq!(hnsw.tombstone_count(), 0);
        assert_eq!(hnsw.len(), 70);
        assert!(hnsw.contains(&99) && !hnsw.contains(&0));
    }

    #[test]
    fn logged_sync_reconciles_the_shared_index_and_reports() {
        let storage = Storage::open_in_memory().unwrap();
        let shared = parking_lot::RwLock::new(new_index());
        let gone = storage
            .with_connection(|conn| {
                let id = embedded_memory(conn, &mut shared.write(), "to be removed", None);
                conn.execute("DELETE FROM memories WHERE id = ?", [id])?;
                Ok(id)
            })
            .unwrap();
        let report = sync_hnsw_logged(&storage, &shared).expect("sync succeeds");
        assert_eq!(report.removed, 1);
        assert!(!shared.read().contains(&gone));
    }

    #[test]
    fn warmup_skips_memories_whose_content_was_replaced() {
        let storage = Storage::open_in_memory().unwrap();
        let mut scratch = new_index();
        let (keep, replaced) = storage
            .with_connection(|conn| {
                let keep = embedded_memory(conn, &mut scratch, "unchanged", None);
                let replaced = embedded_memory(conn, &mut scratch, "will be rewritten", None);
                // update_memory leaves the old embeddings row but clears the flag.
                conn.execute(
                    "UPDATE memories SET has_embedding = 0 WHERE id = ?",
                    [replaced],
                )?;
                Ok((keep, replaced))
            })
            .unwrap();
        let mut warmed = new_index();
        storage
            .with_connection(|conn| crate::search::warmup_hnsw_from_db(conn, &mut warmed))
            .unwrap();
        assert!(warmed.contains(&keep));
        assert!(
            !warmed.contains(&replaced),
            "stale vector must not be replayed"
        );
    }

    #[test]
    fn warmup_drops_checkpointed_vectors_deleted_after_the_checkpoint() {
        let storage = Storage::open_in_memory().unwrap();
        let mut live = new_index();
        let (keep, deleted) = storage
            .with_connection(|conn| {
                let keep = embedded_memory(conn, &mut live, "survives", None);
                let deleted = embedded_memory(conn, &mut live, "deleted later", None);
                crate::search::checkpoint_hnsw_to_db(conn, &live, "default")?;
                conn.execute("DELETE FROM memories WHERE id = ?", [deleted])?;
                Ok((keep, deleted))
            })
            .unwrap();
        let mut restarted = new_index();
        storage
            .with_connection(|conn| crate::search::warmup_hnsw_from_db(conn, &mut restarted))
            .unwrap();
        assert!(restarted.contains(&keep));
        assert!(
            !restarted.contains(&deleted),
            "checkpoint must be reconciled"
        );
    }

    #[test]
    fn v08_vector_committed_before_checkpoint_without_observer_is_recovered_on_restart() {
        let storage = Storage::open_in_memory().unwrap();
        let mut live = new_index();
        let (m1, m2) = storage
            .with_connection(|conn| {
                // M1 is committed in SQLite AND mirrored into `live` HNSW (non-empty checkpoint).
                let m1 = embedded_memory(conn, &mut live, "already in hnsw", None);

                // M2 commits its embedding in SQLite at t1, then worker pauses BEFORE observer
                // inserts M2 into `live` HNSW.
                let input = CreateMemoryInput {
                    content: "committed before observer".to_string(),
                    memory_type: MemoryType::Todo,
                    tags: vec![],
                    metadata: Default::default(),
                    importance: None,
                    scope: Default::default(),
                    workspace: None,
                    tier: MemoryTier::Permanent,
                    defer_embedding: true,
                    ttl_seconds: None,
                    dedup_mode: Default::default(),
                    dedup_threshold: None,
                    event_time: None,
                    event_duration_seconds: None,
                    trigger_pattern: None,
                    summary_of_id: None,
                    media_url: None,
                };
                let m2 = create_memory(conn, &input).expect("create m2").id;
                enqueue_embedding_job(conn, m2).expect("enqueue m2");
                let vec2 = vector(m2 as usize);
                assert!(persist_computed_embedding(
                    conn,
                    m2,
                    "committed before observer",
                    &vec2,
                    "test",
                )
                .expect("persist m2"));

                // Advance wall clock slightly so checkpoint.created_at > m2.embedding.created_at.
                std::thread::sleep(std::time::Duration::from_millis(10));
                crate::search::checkpoint_hnsw_to_db(conn, &live, "default")?;
                Ok((m1, m2))
            })
            .unwrap();

        let mut restarted = new_index();
        storage
            .with_connection(|conn| crate::search::warmup_hnsw_from_db(conn, &mut restarted))
            .unwrap();

        assert!(restarted.contains(&m1));
        assert!(
            restarted.contains(&m2),
            "V-08: vector committed before checkpoint (prior to observer) was omitted on restart"
        );
    }

    #[test]
    fn v09_corrupt_checkpoint_blob_and_failed_checkpoint_write_are_observable_and_recoverable() {
        let storage = Storage::open_in_memory().unwrap();
        let mut live = new_index();
        let id = storage
            .with_connection(|conn| {
                let id = embedded_memory(conn, &mut live, "survives corrupt blob", None);
                // Insert a corrupt HNSW checkpoint BLOB for ("test", DIM).
                crate::storage::queries::save_hnsw_checkpoint(
                    conn,
                    "test",
                    DIM,
                    "cosine",
                    1,
                    b"corrupt-not-valid-hnsw-bytes",
                )?;
                Ok(id)
            })
            .unwrap();

        // Warmup must reject the corrupt checkpoint BLOB and recover `id` via SQLite replay.
        let mut recovered = new_index();
        let count = storage
            .with_connection(|conn| {
                crate::search::warmup_hnsw_for_model(conn, &mut recovered, "test")
            })
            .unwrap();
        assert_eq!(count, 1);
        assert!(recovered.contains(&id));

        // V-09: When `hnsw_checkpoints` write fails (e.g., table dropped/read-only),
        // `checkpoint_hnsw_logged` must surface `Err` rather than silently succeeding.
        let shared = parking_lot::RwLock::new(recovered);
        storage
            .with_connection(|conn| {
                conn.execute_batch("DROP TABLE hnsw_checkpoints;")?;
                Ok(())
            })
            .unwrap();
        let err = crate::search::checkpoint_hnsw_logged(&storage, &shared, "test")
            .expect_err("checkpoint write failure must be observable");
        assert!(
            err.to_string().contains("hnsw_checkpoints"),
            "unexpected checkpoint error: {err}"
        );
    }

    #[test]
    fn v10_warmup_isolates_same_dimension_models_and_rejects_metric_mismatch() {
        let storage = Storage::open_in_memory().unwrap();
        let (tfidf_id, minilm_id) = storage
            .with_connection(|conn| {
                // Memory 1 embedded under "tfidf" (4d) and checkpointed under "tfidf".
                let mut tfidf_hnsw = new_index();
                let m_tfidf = CreateMemoryInput {
                    content: "tfidf space memory".to_string(),
                    memory_type: MemoryType::Todo,
                    tags: vec![],
                    metadata: Default::default(),
                    importance: None,
                    scope: Default::default(),
                    workspace: None,
                    tier: MemoryTier::Permanent,
                    defer_embedding: true,
                    ttl_seconds: None,
                    dedup_mode: Default::default(),
                    dedup_threshold: None,
                    event_time: None,
                    event_duration_seconds: None,
                    trigger_pattern: None,
                    summary_of_id: None,
                    media_url: None,
                };
                let id1 = create_memory(conn, &m_tfidf)?.id;
                enqueue_embedding_job(conn, id1)?;
                let v1 = vec![1.0, 0.0, 0.0, 0.0];
                assert!(persist_computed_embedding(
                    conn,
                    id1,
                    "tfidf space memory",
                    &v1,
                    "tfidf",
                )?);
                tfidf_hnsw.insert(id1, &v1);
                crate::search::checkpoint_hnsw_to_db(conn, &tfidf_hnsw, "tfidf")?;

                // Memory 2 embedded under "all-MiniLM-L6-v2" with the EXACT SAME dimension (4d)!
                let m_minilm = CreateMemoryInput {
                    content: "minilm space memory".to_string(),
                    ..m_tfidf
                };
                let id2 = create_memory(conn, &m_minilm)?.id;
                enqueue_embedding_job(conn, id2)?;
                let v2 = vec![0.0, 1.0, 0.0, 0.0];
                assert!(persist_computed_embedding(
                    conn,
                    id2,
                    "minilm space memory",
                    &v2,
                    "all-MiniLM-L6-v2",
                )?);
                Ok((id1, id2))
            })
            .unwrap();

        // Restarting under "all-MiniLM-L6-v2" (same 4d!) must NOT load the "tfidf" checkpoint
        // or mix "tfidf" vectors into the "all-MiniLM-L6-v2" HNSW index!
        let mut minilm_index = new_index();
        storage
            .with_connection(|conn| {
                crate::search::warmup_hnsw_for_model(conn, &mut minilm_index, "all-MiniLM-L6-v2")
            })
            .unwrap();
        assert!(minilm_index.contains(&minilm_id));
        assert!(
            !minilm_index.contains(&tfidf_id),
            "V-10: vectors from another embedding model of identical dimension must never mix"
        );

        // Metric switch ("tfidf" checkpoint was Cosine; new index is DotProduct):
        // must reject the Cosine checkpoint and rebuild cleanly in DotProduct metric!
        let mut dot_index = HnswIndex::new(HnswConfig::new(DIM, VectorMetric::DotProduct));
        storage
            .with_connection(|conn| {
                crate::search::warmup_hnsw_for_model(conn, &mut dot_index, "tfidf")
            })
            .unwrap();
        assert_eq!(dot_index.config().metric, VectorMetric::DotProduct);
        assert!(dot_index.contains(&tfidf_id));
        assert!(!dot_index.contains(&minilm_id));
    }
}
