//! Search functionality for Engram
//!
//! Implements:
//! - BM25 full-text search (RML-876)
//! - Fuzzy/typo-tolerant search (RML-877)
//! - Search result explanation (RML-878)
//! - Adaptive search strategy (RML-898)
//! - Hybrid search with RRF
//! - Aggregation queries (RML-880)
//! - Search result reranking (RML-927)
//! - Search result caching with adaptive thresholds (ENG-36)

mod aggregation;
mod bm25;
pub mod explain;
pub mod feedback;
mod fuzzy;
pub mod hnsw;
pub mod hnsw_sync;
mod hybrid;
mod hydration;
mod metadata;
pub mod mmr;
mod rerank;
pub mod result_cache;
pub mod semantic_cache;
pub mod utility;
pub mod vector;

#[cfg(feature = "neural-rerank")]
pub mod neural_rerank;

pub use aggregation::*;
pub use bm25::*;
pub use explain::*;
pub use fuzzy::*;
pub use hnsw::*;
pub use hybrid::*;
pub use metadata::*;
pub use mmr::*;
pub use rerank::*;
pub use result_cache::*;
pub use vector::*;

use crate::types::SearchStrategy;

/// Run several reads against one SQLite snapshot. An open transaction already
/// provides it and stays under the caller's control. DEFERRED never takes the
/// write lock, so searches do not contend with writers.
fn with_read_snapshot<T>(
    conn: &rusqlite::Connection,
    read: impl FnOnce() -> crate::error::Result<T>,
) -> crate::error::Result<T> {
    if !conn.is_autocommit() {
        return read();
    }
    let snapshot =
        rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Deferred)?;
    let output = read()?;
    snapshot.commit()?;
    Ok(output)
}

/// Analyze query to determine optimal search strategy (RML-898)
pub fn select_search_strategy(query: &str) -> SearchStrategy {
    let query = query.trim();
    let word_count = query.split_whitespace().count();
    let has_quotes = query.contains('"');
    let has_operators = query.contains(':')
        || query.contains(" AND ")
        || query.contains(" OR ")
        || query.contains(" NOT ");
    let has_special = query.contains('*') || query.contains('?');

    // Explicit search syntax → keyword only
    if has_quotes || has_operators || has_special {
        return SearchStrategy::KeywordOnly;
    }

    // Very short queries → keyword (faster, usually precise enough)
    if word_count <= 2 {
        return SearchStrategy::KeywordOnly;
    }

    // Long conceptual queries → semantic
    if word_count >= 8 {
        return SearchStrategy::SemanticOnly;
    }

    // Default → hybrid
    SearchStrategy::Hybrid
}

/// Strategy for deduplicating search results across result sets
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DedupeStrategy {
    /// Deduplicate by memory ID (default, fastest)
    #[default]
    ById,
    /// Deduplicate by content hash (catches duplicates with different IDs)
    ByContentHash,
}

/// Configuration for search thresholds
#[derive(Debug, Clone)]
pub struct SearchConfig {
    /// Word count threshold for short queries (keyword-only)
    pub short_threshold: usize,
    /// Word count threshold for long queries (semantic-only)
    pub long_threshold: usize,
    /// Minimum score to include in results
    pub min_score: f32,
    /// Weight for keyword score in hybrid search
    pub keyword_weight: f32,
    /// Weight for semantic score in hybrid search
    pub semantic_weight: f32,
    /// RRF constant (k parameter, default: 60)
    /// Higher values favor lower-ranked results, lower values favor top results
    pub rrf_k: f32,
    /// Boost factor for project context memories when metadata.project_path matches cwd
    pub project_context_boost: f32,
    /// Current working directory for project context matching
    pub project_context_path: Option<String>,
    /// Deduplication strategy for hybrid search
    pub dedupe_strategy: DedupeStrategy,
    /// Whether in-memory HNSW approximate nearest neighbor search is enabled.
    ///
    /// Opt-in: defaults to `false` until the benchmark required by RFC 0003
    /// ("avoid adding ANN/HNSW as default until measured") exists. Semantic
    /// search falls back to the exact SQLite scan when disabled.
    pub hnsw_enabled: bool,
    /// Number of candidates to evaluate during HNSW search phase (ef_search)
    pub hnsw_ef_search: usize,
    /// Number of candidates to evaluate during HNSW construction phase (ef_construction)
    pub hnsw_ef_construction: usize,
    /// Max connections per node at higher layers in HNSW
    pub hnsw_m: usize,
    /// Max connections per node at layer 0 in HNSW
    pub hnsw_m_max0: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            short_threshold: 2,
            long_threshold: 8,
            min_score: 0.1,
            keyword_weight: 0.4,
            semantic_weight: 0.6,
            rrf_k: 60.0,
            project_context_boost: 0.2,
            project_context_path: None,
            dedupe_strategy: DedupeStrategy::default(),
            // Opt-in until the RFC 0003 benchmark exists.
            hnsw_enabled: false,
            hnsw_ef_search: 64,
            hnsw_ef_construction: 128,
            hnsw_m: 16,
            hnsw_m_max0: 32,
        }
    }
}

/// Warm up and populate an HNSW index from SQLite checkpoints and stored embedding BLOBs.
///
/// If a valid HNSW checkpoint exists for the `"default"` `(model, dimensions, metric)` triple,
/// the graph is deserialized in $O(N)$ (avoiding full BLOB decoding and graph reconstruction),
/// incremental updates are applied, and any live SQLite vector missing from the checkpoint (for
/// example committed prior to in-memory observer execution) is backfilled. Otherwise, all valid
/// embeddings matching the index dimension are replayed into the index.
///
/// Prefer [`warmup_hnsw_for_model`] in multi-model runtimes so checkpoints and vector replay are
/// strictly scoped to `(model, dimensions, metric)`.
///
/// Returns the number of vectors in the warmed up index.
pub fn warmup_hnsw_from_db(
    conn: &rusqlite::Connection,
    hnsw: &mut HnswIndex<i64>,
) -> crate::error::Result<usize> {
    replay_hnsw_internal(conn, hnsw, "default", None)?;
    // A restored checkpoint can predate deletes, expiries, supersedes and
    // content rewrites: drop everything the database no longer considers live.
    hnsw_sync::reconcile_hnsw_with_db(conn, hnsw)?;
    Ok(hnsw.len())
}

/// Model-scoped HNSW warmup enforcing `(model, dimensions, metric)` vector-space identity (V-10)
/// and live-ID gap recovery for pre-checkpoint commits without observer mirroring (V-08).
pub fn warmup_hnsw_for_model(
    conn: &rusqlite::Connection,
    hnsw: &mut HnswIndex<i64>,
    model: &str,
) -> crate::error::Result<usize> {
    replay_hnsw_internal(conn, hnsw, model, Some(model))?;
    hnsw_sync::reconcile_hnsw_for_model(conn, hnsw, model)?;
    Ok(hnsw.len())
}

fn vector_metric_str(metric: VectorMetric) -> &'static str {
    match metric {
        VectorMetric::Cosine => "cosine",
        VectorMetric::DotProduct => "dot_product",
        VectorMetric::Euclidean => "euclidean",
    }
}

pub(crate) fn decode_embedding_blob(bytes: &[u8], expected_dim: usize) -> Option<Vec<f32>> {
    let mut vector = Vec::new();
    decode_embedding_into(bytes, expected_dim, &mut vector)?;
    Some(vector)
}

/// [`decode_embedding_blob`] into a buffer that a scan reuses across rows.
///
/// The buffer is cleared first, so a rejected blob never exposes earlier data.
fn decode_embedding_into<'a>(
    bytes: &[u8],
    expected_dim: usize,
    buffer: &'a mut Vec<f32>,
) -> Option<&'a [f32]> {
    buffer.clear();
    if bytes.len() != expected_dim.checked_mul(4)? {
        return None;
    }
    buffer.extend(
        bytes
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
    );
    Some(buffer.as_slice())
}

fn replay_hnsw_internal(
    conn: &rusqlite::Connection,
    hnsw: &mut HnswIndex<i64>,
    checkpoint_model: &str,
    embedding_model_filter: Option<&str>,
) -> crate::error::Result<usize> {
    let dim = hnsw.config().dim;
    let expected_metric = hnsw.config().metric;
    let expected_metric_str = vector_metric_str(expected_metric);

    // Clear caller-supplied index before full replay or mismatched checkpoint fallback so stale
    // in-memory entries from a previous configuration never survive.
    *hnsw = HnswIndex::new(hnsw.config().clone());

    // 1. Try restoring from latest checkpoint matching (checkpoint_model, dim, metric)
    match crate::storage::queries::get_latest_hnsw_checkpoint_for_metric(
        conn,
        checkpoint_model,
        dim,
        expected_metric_str,
    ) {
        Ok(Some(ckpt)) => {
            if ckpt.metric != expected_metric_str {
                tracing::warn!(
                    model = %checkpoint_model,
                    checkpoint_metric = %ckpt.metric,
                    expected_metric = %expected_metric_str,
                    "Ignoring HNSW checkpoint due to distance metric mismatch; rebuilding from SQLite"
                );
            } else {
                match HnswIndex::load_from_bytes(&ckpt.checkpoint_blob) {
                    Ok(loaded_index)
                        if loaded_index.config().dim == dim
                            && loaded_index.config().metric == expected_metric =>
                    {
                        *hnsw = loaded_index;
                        let checkpoint_time = ckpt.created_at;

                        // 1a. Timestamp catch-up for embeddings created or updated at/after checkpoint
                        let catchup_count = catch_up_since_checkpoint(
                            conn,
                            hnsw,
                            dim,
                            &checkpoint_time,
                            embedding_model_filter,
                        )?;

                        // 1b. Close V-08 commit->observer->checkpoint window: scan lightweight live IDs
                        // (without reading BLOBs) and backfill any committed vector absent from `hnsw`.
                        let backfilled =
                            backfill_missing_live_vectors(conn, hnsw, dim, embedding_model_filter)?;

                        tracing::debug!(
                            model = %checkpoint_model,
                            vectors = hnsw.len(),
                            catchup_count,
                            backfilled,
                            "HNSW checkpoint restored and reconciled against SQLite"
                        );
                        return Ok(hnsw.len());
                    }
                    Ok(loaded_index) => {
                        tracing::warn!(
                            model = %checkpoint_model,
                            loaded_dim = loaded_index.config().dim,
                            expected_dim = dim,
                            "Ignoring HNSW checkpoint due to serialized config mismatch; rebuilding from SQLite"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            model = %checkpoint_model,
                            error = %crate::observability::redact::redacted(&e),
                            "Corrupt or incompatible HNSW checkpoint BLOB; rebuilding from SQLite"
                        );
                    }
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(
                model = %checkpoint_model,
                error = %crate::observability::redact::redacted(&e),
                "Failed to read HNSW checkpoint table; rebuilding from SQLite"
            );
        }
    }

    // 2. Full replay fallback from canonical SQLite embeddings
    full_replay_from_sqlite(conn, hnsw, dim, embedding_model_filter)
}

fn catch_up_since_checkpoint(
    conn: &rusqlite::Connection,
    hnsw: &mut HnswIndex<i64>,
    dim: usize,
    checkpoint_time: &str,
    embedding_model_filter: Option<&str>,
) -> crate::error::Result<usize> {
    let mut count = 0;
    match embedding_model_filter {
        Some(model) => {
            let mut stmt = conn.prepare(
                "SELECT e.memory_id, e.embedding, e.dimensions
                 FROM embeddings e
                 INNER JOIN memories m ON e.memory_id = m.id
                 WHERE m.valid_to IS NULL AND m.has_embedding = 1
                   AND e.model = ?1 AND e.dimensions = ?2
                   AND (e.created_at >= ?3 OR m.updated_at >= ?3)",
            )?;
            let mut rows = stmt.query(rusqlite::params![model, dim as i64, checkpoint_time])?;
            while let Some(row) = rows.next()? {
                let memory_id: i64 = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                let dimensions: usize = row.get(2)?;
                if dimensions == dim {
                    if let Some(vector) = decode_embedding_blob(&bytes, dim) {
                        hnsw.insert(memory_id, &vector);
                        count += 1;
                    }
                }
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT e.memory_id, e.embedding, e.dimensions
                 FROM embeddings e
                 INNER JOIN memories m ON e.memory_id = m.id
                 WHERE m.valid_to IS NULL AND m.has_embedding = 1
                   AND e.dimensions = ?1
                   AND (e.created_at >= ?2 OR m.updated_at >= ?2)",
            )?;
            let mut rows = stmt.query(rusqlite::params![dim as i64, checkpoint_time])?;
            while let Some(row) = rows.next()? {
                let memory_id: i64 = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                let dimensions: usize = row.get(2)?;
                if dimensions == dim {
                    if let Some(vector) = decode_embedding_blob(&bytes, dim) {
                        hnsw.insert(memory_id, &vector);
                        count += 1;
                    }
                }
            }
        }
    }
    Ok(count)
}

fn backfill_missing_live_vectors(
    conn: &rusqlite::Connection,
    hnsw: &mut HnswIndex<i64>,
    dim: usize,
    embedding_model_filter: Option<&str>,
) -> crate::error::Result<usize> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut missing_ids = Vec::new();
    match embedding_model_filter {
        Some(model) => {
            let mut stmt = conn.prepare(
                "SELECT e.memory_id
                 FROM embeddings e
                 INNER JOIN memories m ON e.memory_id = m.id
                 WHERE m.valid_to IS NULL AND m.has_embedding = 1
                   AND (m.expires_at IS NULL OR m.expires_at > ?1)
                   AND e.model = ?2 AND e.dimensions = ?3",
            )?;
            let mut rows = stmt.query(rusqlite::params![now, model, dim as i64])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                if !hnsw.contains(&id) {
                    missing_ids.push(id);
                }
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT e.memory_id
                 FROM embeddings e
                 INNER JOIN memories m ON e.memory_id = m.id
                 WHERE m.valid_to IS NULL AND m.has_embedding = 1
                   AND (m.expires_at IS NULL OR m.expires_at > ?1)
                   AND e.dimensions = ?2",
            )?;
            let mut rows = stmt.query(rusqlite::params![now, dim as i64])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                if !hnsw.contains(&id) {
                    missing_ids.push(id);
                }
            }
        }
    }

    if missing_ids.is_empty() {
        return Ok(0);
    }

    let mut backfilled = 0;
    let mut fetch_stmt =
        conn.prepare("SELECT embedding, dimensions FROM embeddings WHERE memory_id = ?1")?;
    for id in missing_ids {
        let maybe_blob: Option<(Vec<u8>, usize)> = fetch_stmt
            .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
            .ok();
        if let Some((bytes, dimensions)) = maybe_blob {
            if dimensions == dim {
                if let Some(vector) = decode_embedding_blob(&bytes, dim) {
                    hnsw.insert(id, &vector);
                    backfilled += 1;
                }
            }
        }
    }
    Ok(backfilled)
}

fn full_replay_from_sqlite(
    conn: &rusqlite::Connection,
    hnsw: &mut HnswIndex<i64>,
    dim: usize,
    embedding_model_filter: Option<&str>,
) -> crate::error::Result<usize> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut count = 0;
    match embedding_model_filter {
        Some(model) => {
            let mut stmt = conn.prepare(
                "SELECT e.memory_id, e.embedding, e.dimensions
                 FROM embeddings e
                 INNER JOIN memories m ON e.memory_id = m.id
                 WHERE m.valid_to IS NULL AND m.has_embedding = 1
                   AND (m.expires_at IS NULL OR m.expires_at > ?1)
                   AND e.model = ?2 AND e.dimensions = ?3",
            )?;
            let mut rows = stmt.query(rusqlite::params![now, model, dim as i64])?;
            while let Some(row) = rows.next()? {
                let memory_id: i64 = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                let dimensions: usize = row.get(2)?;
                if dimensions == dim {
                    if let Some(vector) = decode_embedding_blob(&bytes, dim) {
                        hnsw.insert(memory_id, &vector);
                        count += 1;
                    }
                }
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT e.memory_id, e.embedding, e.dimensions
                 FROM embeddings e
                 INNER JOIN memories m ON e.memory_id = m.id
                 WHERE m.valid_to IS NULL AND m.has_embedding = 1
                   AND (m.expires_at IS NULL OR m.expires_at > ?1)
                   AND e.dimensions = ?2",
            )?;
            let mut rows = stmt.query(rusqlite::params![now, dim as i64])?;
            while let Some(row) = rows.next()? {
                let memory_id: i64 = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                let dimensions: usize = row.get(2)?;
                if dimensions == dim {
                    if let Some(vector) = decode_embedding_blob(&bytes, dim) {
                        hnsw.insert(memory_id, &vector);
                        count += 1;
                    }
                }
            }
        }
    }
    Ok(count)
}

/// Save a snapshot checkpoint of the HNSW index to SQLite.
pub fn checkpoint_hnsw_to_db(
    conn: &rusqlite::Connection,
    hnsw: &HnswIndex<i64>,
    model: &str,
) -> crate::error::Result<i64> {
    let blob = hnsw.save_to_bytes()?;
    let metric_str = vector_metric_str(hnsw.config().metric);
    let checkpoint_id = crate::storage::queries::save_hnsw_checkpoint(
        conn,
        model,
        hnsw.config().dim,
        metric_str,
        hnsw.len(),
        &blob,
    )?;
    if let Err(e) = crate::storage::queries::prune_old_hnsw_checkpoints_for_metric(
        conn,
        model,
        hnsw.config().dim,
        metric_str,
        2,
    ) {
        tracing::warn!(
            model = %model,
            error = %crate::observability::redact::redacted(&e),
            "Failed to prune old HNSW checkpoints"
        );
    }
    Ok(checkpoint_id)
}

/// Persist an HNSW checkpoint under the `storage -> hnsw_index` lock order and
/// emit structured error logs on failure instead of silently discarding errors (V-09).
pub fn checkpoint_hnsw_logged(
    storage: &crate::storage::Storage,
    hnsw: &parking_lot::RwLock<HnswIndex<i64>>,
    model: &str,
) -> crate::error::Result<Option<i64>> {
    let result = storage.with_connection(|conn| {
        let index = hnsw.read();
        if index.is_empty() {
            return Ok(None);
        }
        checkpoint_hnsw_to_db(conn, &index, model).map(Some)
    });

    if let Err(ref e) = result {
        tracing::error!(
            model = %model,
            error = %crate::observability::redact::redacted(e),
            "Failed to persist HNSW checkpoint to SQLite"
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hnsw_is_opt_in_by_default() {
        let config = SearchConfig::default();
        assert!(
            !config.hnsw_enabled,
            "HNSW must stay off by default until the RFC 0003 benchmark exists"
        );
        let opted_in = SearchConfig {
            hnsw_enabled: true,
            ..SearchConfig::default()
        };
        assert!(opted_in.hnsw_enabled, "HNSW stays available via config");
    }

    #[test]
    fn hnsw_checkpoints_are_isolated_and_pruned_per_metric() {
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let model = "tfidf";
        let dim = 3usize;

        let mut cosine = HnswIndex::new(HnswConfig::new(dim, VectorMetric::Cosine));
        cosine.insert(1, &[1.0, 0.0, 0.0]);
        let mut euclidean = HnswIndex::new(HnswConfig::new(dim, VectorMetric::Euclidean));
        euclidean.insert(2, &[0.0, 1.0, 0.0]);

        storage
            .with_connection(|conn| {
                // Save 1 euclidean checkpoint and 3 cosine checkpoints; pruning cosine to 2
                // must never delete or hide the euclidean checkpoint.
                let euclid_id = checkpoint_hnsw_to_db(conn, &euclidean, model)?;
                let _c1 = checkpoint_hnsw_to_db(conn, &cosine, model)?;
                let _c2 = checkpoint_hnsw_to_db(conn, &cosine, model)?;
                let _c3 = checkpoint_hnsw_to_db(conn, &cosine, model)?;

                let latest_euclid = crate::storage::queries::get_latest_hnsw_checkpoint_for_metric(
                    conn,
                    model,
                    dim,
                    "euclidean",
                )?
                .expect("euclidean checkpoint must survive cosine pruning");
                assert_eq!(latest_euclid.id, euclid_id);
                assert_eq!(latest_euclid.metric, "euclidean");

                let latest_cosine = crate::storage::queries::get_latest_hnsw_checkpoint_for_metric(
                    conn,
                    model,
                    dim,
                    "cosine",
                )?
                .expect("latest cosine checkpoint must remain");
                assert_eq!(latest_cosine.metric, "cosine");

                let cosine_count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM hnsw_checkpoints WHERE model = ?1 AND dimensions = ?2 AND metric = 'cosine'",
                    rusqlite::params![model, dim as i64],
                    |row| row.get(0),
                )?;
                assert_eq!(cosine_count, 2);

                // Even strict prune_old_hnsw_checkpoints_for_metric(..., "cosine", 1) keeps euclidean.
                let deleted = crate::storage::queries::prune_old_hnsw_checkpoints_for_metric(
                    conn, model, dim, "cosine", 1,
                )?;
                assert_eq!(deleted, 1);
                let survived_euclid =
                    crate::storage::queries::get_latest_hnsw_checkpoint_for_metric(
                        conn,
                        model,
                        dim,
                        "euclidean",
                    )?;
                assert!(survived_euclid.is_some());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn reused_decode_buffer_never_exposes_the_previous_vector() {
        let bytes_of =
            |vector: &[f32]| -> Vec<u8> { vector.iter().flat_map(|v| v.to_le_bytes()).collect() };
        let mut buffer = Vec::new();
        for vector in [[1.5_f32, -2.0], [-0.0, f32::MIN_POSITIVE]] {
            let bytes = bytes_of(&vector);
            let decoded = decode_embedding_into(&bytes, 2, &mut buffer).unwrap();
            assert_eq!(bytes_of(decoded), bytes);

            // Empty, truncated, one component short and one too many.
            for length in [0, 7, 4, 12] {
                let rejected = vec![1_u8; length];
                assert!(decode_embedding_into(&rejected, 2, &mut buffer).is_none());
                assert!(buffer.is_empty(), "length {length}");
            }
        }
        assert!(decode_embedding_into(&[], usize::MAX, &mut buffer).is_none());
        assert!(decode_embedding_into(&[], 0, &mut buffer).is_some_and(|v| v.is_empty()));
    }

    #[test]
    fn test_strategy_selection() {
        // Short queries → keyword
        assert_eq!(select_search_strategy("auth"), SearchStrategy::KeywordOnly);
        assert_eq!(
            select_search_strategy("jwt token"),
            SearchStrategy::KeywordOnly
        );

        // Quoted → keyword
        assert_eq!(
            select_search_strategy("\"exact phrase\""),
            SearchStrategy::KeywordOnly
        );

        // Operators → keyword
        assert_eq!(
            select_search_strategy("auth AND jwt"),
            SearchStrategy::KeywordOnly
        );

        // Medium → hybrid
        assert_eq!(
            select_search_strategy("how does authentication work"),
            SearchStrategy::Hybrid
        );

        // Long → semantic
        assert_eq!(
            select_search_strategy(
                "explain the authentication flow with jwt tokens and refresh mechanism"
            ),
            SearchStrategy::SemanticOnly
        );
    }
}
