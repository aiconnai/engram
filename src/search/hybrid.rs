//! Hybrid search combining BM25 and semantic search
//!
//! Uses Reciprocal Rank Fusion (RRF) to combine results from
//! keyword and vector search.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use super::hydration::load_memories_with_tags;
#[cfg(test)]
use super::hydration::HYDRATION_CHUNK;
use super::with_read_snapshot;
use chrono::Utc;
use rusqlite::Connection;

use super::bm25::bm25_search_complete_with_options;
use super::{select_search_strategy, SearchConfig};
use crate::error::{EngramError, Result};
use crate::storage::filter::{parse_filter, SqlBuilder};
#[cfg(test)]
use crate::storage::queries::memory_from_row;
use crate::types::{MatchInfo, Memory, MemoryId, SearchOptions, SearchResult, SearchStrategy};

fn boosted_score(score: f32, config: &SearchConfig) -> f32 {
    score * (1.0 + config.project_context_boost)
}

fn metadata_matches_project(
    metadata: &HashMap<String, serde_json::Value>,
    project_path: &str,
) -> bool {
    metadata.get("project_path").and_then(|path| path.as_str()) == Some(project_path)
}

fn apply_project_context_boost(memory: &Memory, score: f32, config: &SearchConfig) -> f32 {
    if let Some(ref project_path) = config.project_context_path {
        // Check if memory is a project context memory matching the current path
        if memory.tags.iter().any(|tag| tag == "project-context")
            && metadata_matches_project(&memory.metadata, project_path)
        {
            return boosted_score(score, config);
        }
    }
    score
}

/// Perform hybrid search with automatic strategy selection and optional HNSW acceleration
pub fn hybrid_search_with_hnsw(
    conn: &Connection,
    query: &str,
    query_embedding: Option<&[f32]>,
    options: &SearchOptions,
    config: &SearchConfig,
    hnsw_index: Option<&crate::search::hnsw::HnswIndex<i64>>,
) -> Result<Vec<SearchResult>> {
    hybrid_search_for_model(
        conn,
        query,
        query_embedding,
        options,
        config,
        hnsw_index,
        None,
    )
}

/// Bind provider-backed queries to their vector space. The legacy API accepts
/// anonymous vectors and has no model identity to validate.
pub fn hybrid_search_for_model(
    conn: &Connection,
    query: &str,
    query_embedding: Option<&[f32]>,
    options: &SearchOptions,
    config: &SearchConfig,
    hnsw_index: Option<&crate::search::hnsw::HnswIndex<i64>>,
    model: Option<&str>,
) -> Result<Vec<SearchResult>> {
    let query_embedding = query_embedding.map(|values| QueryVector { values, model });
    let strategy = options
        .strategy
        .unwrap_or_else(|| select_search_strategy(query));
    let limit = options.limit.unwrap_or(20).max(0);
    let offset = options.offset.unwrap_or(0).max(0);
    let fetch_limit = limit.saturating_add(offset);
    let min_score = options.min_score.unwrap_or(config.min_score);

    let mut results = match strategy {
        SearchStrategy::KeywordOnly => {
            keyword_only_search(conn, query, fetch_limit, min_score, options, config)?
        }
        SearchStrategy::SemanticOnly => {
            if let Some(embedding) = query_embedding {
                semantic_only_search_with_hnsw(
                    conn,
                    embedding,
                    fetch_limit,
                    min_score,
                    options,
                    config,
                    hnsw_index,
                )?
            } else {
                // Fallback to keyword if no embedding
                keyword_only_search(conn, query, fetch_limit, min_score, options, config)?
            }
        }
        SearchStrategy::Hybrid => {
            if let Some(embedding) = query_embedding {
                rrf_hybrid_search_with_hnsw(
                    conn,
                    query,
                    embedding,
                    fetch_limit,
                    min_score,
                    options,
                    config,
                    hnsw_index,
                )?
            } else {
                keyword_only_search(conn, query, fetch_limit, min_score, options, config)?
            }
        }
    };

    if offset > 0 {
        let skip = (offset as usize).min(results.len());
        results.drain(..skip);
    }
    results.truncate(limit as usize);

    Ok(results)
}

/// Perform hybrid search with automatic strategy selection (legacy signature)
pub fn hybrid_search(
    conn: &Connection,
    query: &str,
    query_embedding: Option<&[f32]>,
    options: &SearchOptions,
    config: &SearchConfig,
) -> Result<Vec<SearchResult>> {
    hybrid_search_with_hnsw(conn, query, query_embedding, options, config, None)
}

/// Keyword-only search using BM25
fn keyword_only_search(
    conn: &Connection,
    query: &str,
    limit: i64,
    min_score: f32,
    options: &SearchOptions,
    config: &SearchConfig,
) -> Result<Vec<SearchResult>> {
    // When global=true, skip all workspace filters to search across all workspaces.
    let workspace_filter = if options.global {
        None
    } else {
        options.workspace.as_deref()
    };
    let workspaces_filter: Option<&[String]> = if options.global {
        None
    } else {
        options.workspaces.as_deref()
    };

    let bm25_results = bm25_search_complete_with_options(
        conn,
        query,
        limit.saturating_mul(2),
        options.explain,
        options.scope.as_ref(),
        options.filter.as_ref(),
        options.include_transcripts,
        options.include_archived,
        workspace_filter,
        workspaces_filter,
        options.tier.as_ref(),
        options.scope_path.as_deref(),
        options.tags.as_deref(),
        options.memory_type.as_ref(),
    )?;

    let mut results: Vec<SearchResult> = bm25_results
        .into_iter()
        .filter(|r| r.score >= min_score)
        .map(|r| {
            let boosted_score = apply_project_context_boost(&r.memory, r.score, config);
            SearchResult {
                memory: r.memory,
                score: boosted_score,
                match_info: MatchInfo {
                    strategy: SearchStrategy::KeywordOnly,
                    matched_terms: r.matched_terms,
                    highlights: r.highlights,
                    semantic_score: None,
                    keyword_score: Some(r.score),
                },
            }
        })
        .collect();

    // Re-sort after applying boost
    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    results.truncate(limit as usize);

    Ok(results)
}

/// Upper bound on HNSW candidates fetched when post-filters discard results.
const HNSW_MAX_CANDIDATES: usize = 4096;
/// Growth factor applied to the candidate fetch on each widening round.
const HNSW_WIDEN_FACTOR: usize = 4;
/// Client-supplied limit as a count: negative means none, oversized saturates.
fn limit_as_count(limit: i64) -> usize {
    usize::try_from(limit.max(0)).unwrap_or(usize::MAX)
}

/// First HNSW fetch: over-fetch for the post-filters without passing the ceiling.
fn initial_candidate_k(limit: usize) -> usize {
    limit.saturating_mul(3).clamp(16, HNSW_MAX_CANDIDATES)
}

/// Index entries sampled when the bounded count cannot settle the selectivity.
const SELECTIVITY_SAMPLE: usize = 1024;
/// IDs drawn to fill that sample: some belong to deleted or unindexed memories.
const SELECTIVITY_DRAWS: u64 = 8 * SELECTIVITY_SAMPLE as u64;

/// Eligible entries that `population` index entries must hold for the widest
/// round to be expected to return `wanted` results.
///
/// Solves `eligible / population * HNSW_MAX_CANDIDATES >= wanted`, asking for a
/// quarter more than `wanted` because the estimate is noisy. The margin stops at
/// the ceiling, so filters that every entry passes always qualify.
fn eligible_needed(population: usize, wanted: usize) -> usize {
    let target = wanted
        .saturating_mul(5)
        .div_ceil(4)
        .min(HNSW_MAX_CANDIDATES);
    target
        .saturating_mul(population)
        .div_ceil(HNSW_MAX_CANDIDATES)
}

/// Decide whether HNSW rounds can pay off, or the exact scan should run directly.
///
/// The first round already scores `initial_candidate_k` rows from SQLite. With
/// fewer eligible rows than that, the exact scan scores no more vectors than
/// that single round and is complete, so the graph would only add cost. The
/// same holds when even the widest round is not expected to return `wanted`
/// results: every round would be discarded before the exact scan.
///
/// The count stops at `HNSW_MAX_CANDIDATES`. On a large index that can be less
/// than what is needed, and then reaching it proves nothing: a sample of the
/// index settles the fraction instead. Both assume that eligible memories are
/// not concentrated near to, or far from, the query.
///
/// The answer picks a path, never a result: the exact scan is always correct,
/// so the probe does not need to share the snapshot of the scoring phase.
fn ann_is_worthwhile(
    conn: &Connection,
    live: usize,
    wanted: usize,
    query: QueryVector<'_>,
    options: &SearchOptions,
    is_indexed: impl Fn(&MemoryId) -> bool,
) -> Result<bool> {
    let first_round = initial_candidate_k(wanted);
    // Nothing to rank, or one round can examine the whole index: do not probe.
    if wanted == 0 || live <= first_round {
        return Ok(true);
    }
    // No round can return more than the ceiling, nor examine all of `live`.
    if wanted > HNSW_MAX_CANDIDATES {
        return Ok(false);
    }
    let needed = eligible_needed(live, wanted).max(first_round);
    let cap = needed.min(HNSW_MAX_CANDIDATES);
    if count_eligible(conn, query, options, cap)? < cap {
        return Ok(false);
    }
    if cap == needed {
        return Ok(true);
    }
    let sample = sample_indexed_ids(conn, is_indexed)?;
    // IDs too sparse to sample: nothing speaks against the graph.
    if sample.is_empty() {
        return Ok(true);
    }
    let eligible = count_eligible_in_sample(conn, &sample, query, options)?;
    Ok(eligible >= eligible_needed(sample.len(), wanted))
}

/// Draw up to [`SELECTIVITY_SAMPLE`] indexed IDs, spread evenly over the ID range.
///
/// Multiples of the golden ratio cover the range without the aliasing of a fixed
/// stride, and repeat the same sample for the same database.
fn sample_indexed_ids(
    conn: &Connection,
    is_indexed: impl Fn(&MemoryId) -> bool,
) -> Result<Vec<MemoryId>> {
    const GOLDEN_RATIO: u64 = 0x9E37_79B9_7F4A_7C15;
    let max_id: Option<MemoryId> =
        conn.query_row("SELECT MAX(id) FROM memories", [], |row| row.get(0))?;
    let range = u128::from(max_id.unwrap_or(0).max(0).unsigned_abs());
    if range == 0 {
        return Ok(Vec::new());
    }
    let mut sample: Vec<MemoryId> = (1..=SELECTIVITY_DRAWS)
        .map(|draw| {
            let position = u128::from(draw.wrapping_mul(GOLDEN_RATIO));
            ((position * range) >> 64) as MemoryId + 1
        })
        .filter(is_indexed)
        .take(SELECTIVITY_SAMPLE)
        .collect();
    // A repeated ID would count twice in the population.
    sample.sort_unstable();
    sample.dedup();
    Ok(sample)
}

/// Vector and optional model identity travel together through ANN and fallback.
#[derive(Clone, Copy)]
struct QueryVector<'a> {
    values: &'a [f32],
    model: Option<&'a str>,
}

fn semantic_only_search_with_hnsw(
    conn: &Connection,
    query_embedding: QueryVector<'_>,
    limit: i64,
    min_score: f32,
    options: &SearchOptions,
    config: &SearchConfig,
    hnsw_index: Option<&crate::search::hnsw::HnswIndex<i64>>,
) -> Result<Vec<SearchResult>> {
    let mut scan_metric = super::VectorMetric::Cosine;
    if config.hnsw_enabled {
        if let Some(hnsw) = hnsw_index {
            if !hnsw.is_empty() && query_embedding.values.len() == hnsw.config().dim {
                // The exact scan below completes this same search, so it must
                // score on the index scale: `min_score` and the returned scores
                // would otherwise change meaning depending on which path ran.
                scan_metric = hnsw.config().metric;
                let live = hnsw.len();
                let wanted = limit_as_count(limit);
                let is_indexed = |id: &MemoryId| hnsw.contains(id);
                if ann_is_worthwhile(conn, live, wanted, query_embedding, options, is_indexed)? {
                    let mut candidate_k = initial_candidate_k(wanted);
                    let mut previous_eligible: Option<usize> = None;
                    // Post-filtering (workspace, tags, expiry, min_score...) can
                    // discard most candidates: widen the fetch (bounded) until
                    // `limit` eligible results exist or no wider fetch can help.
                    loop {
                        let candidates = hnsw.search(
                            query_embedding.values,
                            candidate_k,
                            Some(config.hnsw_ef_search),
                        );
                        if candidates.is_empty() {
                            break;
                        }
                        // The graph can return fewer than asked while live vectors
                        // remain (unreachable nodes), so count what was examined.
                        let examined_all = candidates.len() >= live;
                        let last_round = examined_all
                            || candidates.len() < candidate_k
                            || candidate_k >= HNSW_MAX_CANDIDATES;
                        // Keep scoring and final hydration on the same snapshot. A
                        // partial ANN round only needs a count to decide whether to
                        // widen or fall back, never its discarded content or tags.
                        let (eligible, hits) = with_read_snapshot(conn, || {
                            let ranked = select_current_vectors(
                                conn,
                                Some(candidates),
                                (query_embedding, hnsw.config().metric),
                                limit,
                                min_score,
                                options,
                                config,
                            )?;
                            let count = ranked.len();
                            let hits = if count >= wanted || (examined_all && count > 0) {
                                Some(hydrate_ranked(conn, ranked)?)
                            } else {
                                None
                            };
                            Ok((count, hits))
                        })?;
                        if let Some(hits) = hits {
                            return Ok(hits);
                        }
                        // Two consecutive rounds with zero eligible results mean the
                        // filters reject (almost) everything: stop instead of paying
                        // the remaining IN(...) scoring rounds under the storage
                        // lock. Nothing is lost: an empty result falls back to the
                        // exact SQLite scan below.
                        let stagnated = eligible == 0 && previous_eligible == Some(0);
                        previous_eligible = Some(eligible);
                        if last_round || stagnated {
                            break;
                        }
                        candidate_k = candidate_k
                            .saturating_mul(HNSW_WIDEN_FACTOR)
                            .min(HNSW_MAX_CANDIDATES);
                    }
                }
            }
        }
    }

    // Fallback to SQLite linear scan
    score_current_vectors(
        conn,
        None,
        (query_embedding, scan_metric),
        limit,
        min_score,
        options,
        config,
    )
}

/// Ranking needs only the ID (the scan adds the vector).
const RANKING_COLUMNS: &str = "m.id";

/// Ranking with a project boost also needs the metadata of tagged memories.
/// `tags.name` is NOCASE, but the boost compares the tag byte by byte.
const BOOSTED_RANKING_COLUMNS: &str = "m.id,
                CASE WHEN EXISTS (
                    SELECT 1 FROM memory_tags pmt JOIN tags pt ON pt.id = pmt.tag_id
                    WHERE pmt.memory_id = m.id
                      AND pt.name = 'project-context' COLLATE BINARY
                ) THEN m.metadata END AS project_metadata";

/// Apply identical snapshot, model and metadata checks to ANN candidates and exact scans.
///
/// Ranks on IDs and vectors first, then hydrates only the finalists. Both
/// phases read one snapshot, so a score always belongs to the content it is
/// returned with, even when another process commits in between.
fn score_current_vectors(
    conn: &Connection,
    candidates: Option<Vec<crate::search::hnsw::HnswCandidate<i64>>>,
    (query, metric): (QueryVector<'_>, super::VectorMetric),
    limit: i64,
    min_score: f32,
    options: &SearchOptions,
    config: &SearchConfig,
) -> Result<Vec<SearchResult>> {
    with_read_snapshot(conn, || {
        let ranked = select_current_vectors(
            conn,
            candidates,
            (query, metric),
            limit,
            min_score,
            options,
            config,
        )?;
        hydrate_ranked(conn, ranked)
    })
}

/// Select finalists inside the caller's read snapshot.
fn select_current_vectors(
    conn: &Connection,
    candidates: Option<Vec<crate::search::hnsw::HnswCandidate<i64>>>,
    (query, metric): (QueryVector<'_>, super::VectorMetric),
    limit: i64,
    min_score: f32,
    options: &SearchOptions,
    config: &SearchConfig,
) -> Result<Vec<RankedVector>> {
    let candidate_ids: Option<Vec<MemoryId>> =
        candidates.map(|found| found.into_iter().map(|candidate| candidate.id).collect());
    if candidate_ids.as_ref().is_some_and(|ids| ids.is_empty()) {
        return Ok(Vec::new());
    }
    let columns = if config.project_context_path.is_some() {
        BOOSTED_RANKING_COLUMNS
    } else {
        RANKING_COLUMNS
    };
    let scan = build_vector_scan(columns, candidate_ids.as_deref(), query, options)?;
    let limit = limit_as_count(limit);
    if limit == 0 {
        return Ok(Vec::new());
    }

    rank_current_vectors(conn, &scan, (query, metric), limit, min_score, config)
}

/// A vector scan with every search filter applied, ready to run.
struct VectorScan {
    sql: String,
    params: Vec<Box<dyn rusqlite::ToSql>>,
}

impl VectorScan {
    fn param_refs(&self) -> Vec<&dyn rusqlite::ToSql> {
        self.params.iter().map(|param| param.as_ref()).collect()
    }
}

/// The embedding of `m` that is valid for the query model (?1) and dimension (?2).
const CURRENT_VECTOR_SOURCE: &str = "FROM embeddings e WHERE e.memory_id=m.id
                 AND (?1 IS NULL OR e.model = ?1)
                 AND e.dimensions = ?2 AND length(e.embedding)=4*e.dimensions";

/// Build the scan that selects `columns` plus `current_vector`.
///
/// The row order breaks score ties. It does not depend on `columns`: no index
/// covers the filters (`has_embedding` is in none), so the selected columns
/// cannot change the query plan.
fn build_vector_scan(
    columns: &str,
    candidate_ids: Option<&[MemoryId]>,
    query: QueryVector<'_>,
    options: &SearchOptions,
) -> Result<VectorScan> {
    let select = format!(
        "{columns},
                (SELECT e.embedding {CURRENT_VECTOR_SOURCE}) AS current_vector"
    );
    build_filtered_select(&select, candidate_ids, query, options)
}

/// Count the memories the exact scan would score, stopping at `cap`.
///
/// Rows without a valid vector for this model and dimension do not count: they
/// can never be results, and after a model change they would hide a selective
/// search. The probe checks that without returning or decoding any vector.
fn count_eligible(
    conn: &Connection,
    query: QueryVector<'_>,
    options: &SearchOptions,
    cap: usize,
) -> Result<usize> {
    run_count(conn, &build_eligible_probe(query, options, cap)?)
}

/// Count the members of `sample` the exact scan would score.
fn count_eligible_in_sample(
    conn: &Connection,
    sample: &[MemoryId],
    query: QueryVector<'_>,
    options: &SearchOptions,
) -> Result<usize> {
    run_count(conn, &build_sample_probe(sample, query, options)?)
}

/// Run a probe that returns a single count.
fn run_count(conn: &Connection, probe: &VectorScan) -> Result<usize> {
    let bound = probe.param_refs();
    let count: i64 = conn.query_row(&probe.sql, bound.as_slice(), |row| row.get(0))?;
    Ok(limit_as_count(count))
}

/// Build the query of [`count_eligible`].
///
/// Use a scalar subquery for the vector check. SQLite can turn EXISTS in
/// a WHERE clause into a join, and with statistics older than the vectors it
/// then reads all of `embeddings` for every memory. A scalar subquery stays
/// separate and finds its one vector by primary key. It selects the constant 1,
/// so it is NULL exactly when no valid vector exists.
fn build_eligible_probe(
    query: QueryVector<'_>,
    options: &SearchOptions,
    cap: usize,
) -> Result<VectorScan> {
    let VectorScan { sql, mut params } = build_filtered_select("1", None, query, options)?;
    let sql = format!(
        "SELECT COUNT(*) FROM (
             {sql} AND (SELECT 1 {CURRENT_VECTOR_SOURCE}) IS NOT NULL LIMIT ?
         )"
    );
    params.push(Box::new(i64::try_from(cap).unwrap_or(i64::MAX)));
    Ok(VectorScan { sql, params })
}

/// Build the query of [`count_eligible_in_sample`].
///
/// The correlated `m.id` allows one primary-key lookup per member. With an `IN`
/// list the planner may walk a whole workspace index instead.
///
/// The key must stay the only WHERE term. SQLite can turn an EXISTS found there,
/// such as the filter on tag presence, into a join, and with statistics older
/// than the memories it then scans all of `memories` for every member. The
/// filters are therefore tested in the CASE, which yields NULL for a member that
/// is missing, filtered out or without a valid vector. COUNT skips those.
fn build_sample_probe(
    sample: &[MemoryId],
    query: QueryVector<'_>,
    options: &SearchOptions,
) -> Result<VectorScan> {
    let Filters { sql, mut params } = build_filters(None, query, options)?;
    // The sample must bind last: a bare `?` is numbered after all earlier ones.
    let sql = format!(
        "SELECT COUNT((
             SELECT CASE WHEN {sql} THEN (SELECT 1 {CURRENT_VECTOR_SOURCE}) END
             FROM memories m WHERE m.id = sample.value
         )) FROM json_each(?) AS sample"
    );
    params.push(Box::new(serde_json::to_string(sample)?));
    Ok(VectorScan { sql, params })
}

/// Select `select` from the memories that pass [`build_filters`].
fn build_filtered_select(
    select: &str,
    candidate_ids: Option<&[MemoryId]>,
    query: QueryVector<'_>,
    options: &SearchOptions,
) -> Result<VectorScan> {
    let Filters { sql, params } = build_filters(candidate_ids, query, options)?;
    let sql = format!(
        "SELECT {select}
         FROM memories m
         WHERE {sql}"
    );
    Ok(VectorScan { sql, params })
}

/// A condition on `m`, not a whole statement, with the values it binds.
struct Filters {
    sql: String,
    params: Vec<Box<dyn rusqlite::ToSql>>,
}

/// Build the condition that a memory `m` passes every search filter. The one
/// source of eligibility for scan and probes. It binds ?1 (model) and ?2
/// (dimension) for [`CURRENT_VECTOR_SOURCE`], which the caller must include.
fn build_filters(
    candidate_ids: Option<&[MemoryId]>,
    query: QueryVector<'_>,
    options: &SearchOptions,
) -> Result<Filters> {
    let now = Utc::now().to_rfc3339();
    let mut sql = String::from(
        "m.valid_to IS NULL AND m.has_embedding = 1
           AND (m.expires_at IS NULL OR m.expires_at > ?3)",
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![
        Box::new(query.model.map(str::to_owned)),
        Box::new(query.values.len() as i64),
        Box::new(now),
    ];
    if let Some(ids) = candidate_ids {
        sql.push_str(" AND m.id IN (");
        sql.push_str(&vec!["?"; ids.len()].join(", "));
        sql.push(')');
        for &id in ids {
            params.push(Box::new(id));
        }
    }

    if !options.include_transcripts {
        sql.push_str(" AND m.memory_type != 'transcript_chunk'");
    }

    if !options.include_archived {
        sql.push_str(" AND (m.lifecycle_state IS NULL OR m.lifecycle_state != 'archived')");
    }

    if let Some(ref filter_json) = options.filter {
        let filter_expr = parse_filter(filter_json)?;
        let mut builder = SqlBuilder::new();
        let filter_sql = builder.build_filter(&filter_expr)?;
        sql.push_str(" AND ");
        sql.push_str(&filter_sql);
        for param in builder.take_params() {
            params.push(param);
        }
    } else {
        if let Some(ref tags) = options.tags {
            if !tags.is_empty() {
                sql.push_str(
                    " AND m.id IN (
                        SELECT mt.memory_id FROM memory_tags mt
                        JOIN tags t ON mt.tag_id = t.id
                        WHERE t.name IN (",
                );
                let tag_placeholders: Vec<&str> = tags.iter().map(|_| "?").collect();
                sql.push_str(&tag_placeholders.join(", "));
                sql.push_str("))");
                for tag in tags {
                    params.push(Box::new(tag.clone()));
                }
            }
        }

        if let Some(ref memory_type) = options.memory_type {
            sql.push_str(" AND m.memory_type = ?");
            params.push(Box::new(memory_type.as_str().to_string()));
        }
    }

    if let Some(ref scope) = options.scope {
        sql.push_str(" AND m.scope_type = ?");
        params.push(Box::new(scope.scope_type().to_string()));
        if let Some(scope_id) = scope.scope_id() {
            sql.push_str(" AND m.scope_id = ?");
            params.push(Box::new(scope_id.to_string()));
        } else {
            sql.push_str(" AND m.scope_id IS NULL");
        }
    }

    if options.global {
        // Search across all workspaces
    } else if let Some(ref workspace) = options.workspace {
        sql.push_str(" AND m.workspace = ?");
        params.push(Box::new(workspace.clone()));
    } else if let Some(ref workspaces) = options.workspaces {
        if !workspaces.is_empty() {
            let ws_placeholders: Vec<&str> = workspaces.iter().map(|_| "?").collect();
            sql.push_str(&format!(
                " AND m.workspace IN ({})",
                ws_placeholders.join(", ")
            ));
            for ws in workspaces {
                params.push(Box::new(ws.clone()));
            }
        }
    }

    if let Some(ref tier) = options.tier {
        sql.push_str(&format!(" AND m.tier = '{}'", tier.as_str()));
    }

    if let Some(ref sp) = options.scope_path {
        let escaped = sp.replace('%', "\\%").replace('_', "\\_");
        sql.push_str(" AND (m.scope_path = ? OR m.scope_path LIKE ? ESCAPE '\\')");
        params.push(Box::new(sp.clone()));
        params.push(Box::new(format!("{}/", escaped) + "%"));
    }

    Ok(Filters { sql, params })
}

/// A scored vector waiting for hydration. Orders best first: higher score,
/// then earlier scan position (what a stable sort over the full scan yields).
struct RankedVector {
    id: MemoryId,
    score: f32,
    similarity: f32,
    sequence: usize,
}

impl Ord for RankedVector {
    fn cmp(&self, other: &Self) -> Ordering {
        // `partial_cmp`, not `total_cmp`: 0.0 and -0.0 must tie.
        other
            .score
            .partial_cmp(&self.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| self.sequence.cmp(&other.sequence))
    }
}

impl PartialOrd for RankedVector {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for RankedVector {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for RankedVector {}

/// Phase 1: score every row of `scan` and keep the best `limit`, best first.
fn rank_current_vectors(
    conn: &Connection,
    scan: &VectorScan,
    (query, metric): (QueryVector<'_>, super::VectorMetric),
    limit: usize,
    min_score: f32,
    config: &SearchConfig,
) -> Result<Vec<RankedVector>> {
    let mut stmt = conn.prepare(&scan.sql)?;
    let vector_column = stmt.column_index("current_vector")?;
    let id_column = stmt.column_index("id")?;
    let mut rows = stmt.query(scan.param_refs().as_slice())?;

    // Graph callbacks can lag the SQLite commit. Use HNSW for candidate IDs
    // only; score the vector stored in the snapshot that hydrates the content.
    // The heap keeps the worst finalist on top. It is not pre-allocated because
    // `limit` comes from the client.
    let score = metric.scorer(query.values);
    let mut best: BinaryHeap<RankedVector> = BinaryHeap::new();
    let mut sequence = 0;
    let mut buffer = Vec::new();
    while let Some(row) = rows.next()? {
        let bytes = match row.get_ref(vector_column)? {
            rusqlite::types::ValueRef::Blob(bytes) => bytes,
            rusqlite::types::ValueRef::Null => continue,
            other => {
                return Err(rusqlite::Error::InvalidColumnType(
                    vector_column,
                    "current_vector".to_owned(),
                    other.data_type(),
                )
                .into());
            }
        };
        let Some(vector) = super::decode_embedding_into(bytes, query.values.len(), &mut buffer)
        else {
            continue;
        };
        let similarity = score(vector);
        if similarity.is_finite() && similarity >= min_score {
            let boosted = match config.project_context_path.as_deref() {
                Some(project_path) => row
                    .get::<_, Option<String>>("project_metadata")?
                    .is_some_and(|json| {
                        // Same leniency as `memory_from_row`: bad JSON is empty metadata.
                        let metadata: HashMap<String, serde_json::Value> =
                            serde_json::from_str(&json).unwrap_or_default();
                        metadata_matches_project(&metadata, project_path)
                    }),
                None => false,
            };
            let hit = RankedVector {
                id: row.get(id_column)?,
                score: if boosted {
                    boosted_score(similarity, config)
                } else {
                    similarity
                },
                similarity,
                sequence,
            };
            sequence += 1;
            if best.len() < limit {
                best.push(hit);
            } else if let Some(mut worst) = best.peek_mut() {
                if hit < *worst {
                    *worst = hit;
                }
            }
        }
    }

    Ok(best.into_sorted_vec())
}

/// Phase 2: load the finalists, keeping their rank order.
fn hydrate_ranked(conn: &Connection, ranked: Vec<RankedVector>) -> Result<Vec<SearchResult>> {
    let ids: Vec<MemoryId> = ranked.iter().map(|hit| hit.id).collect();
    let mut memories = load_memories_with_tags(conn, &ids)?;
    ranked
        .into_iter()
        .map(|hit| {
            let memory = memories.remove(&hit.id).ok_or_else(|| {
                EngramError::Search(format!(
                    "memory {} was scored but is missing from the same read snapshot",
                    hit.id
                ))
            })?;
            Ok(SearchResult {
                memory,
                score: hit.score,
                match_info: MatchInfo {
                    strategy: SearchStrategy::SemanticOnly,
                    matched_terms: vec![],
                    highlights: vec![],
                    semantic_score: Some(hit.similarity),
                    keyword_score: None,
                },
            })
        })
        .collect()
}

/// Hybrid search using Reciprocal Rank Fusion with optional HNSW acceleration
fn rrf_hybrid_search_with_hnsw(
    conn: &Connection,
    query: &str,
    query_embedding: QueryVector<'_>,
    limit: i64,
    min_score: f32,
    options: &SearchOptions,
    config: &SearchConfig,
    hnsw_index: Option<&crate::search::hnsw::HnswIndex<i64>>,
) -> Result<Vec<SearchResult>> {
    // When global=true, skip all workspace filters to search across all workspaces.
    let workspace_filter = if options.global {
        None
    } else {
        options.workspace.as_deref()
    };
    let workspaces_filter: Option<&[String]> = if options.global {
        None
    } else {
        options.workspaces.as_deref()
    };

    // Fetch twice the requested window from each side before fusing. `limit`
    // comes from the client, so the arithmetic must not overflow.
    let fusion_limit = limit.saturating_mul(2);

    // Get keyword results (with all filters applied)
    let keyword_results = bm25_search_complete_with_options(
        conn,
        query,
        fusion_limit,
        false, // Generate explanations only for the fused finalists.
        options.scope.as_ref(),
        options.filter.as_ref(),
        options.include_transcripts,
        options.include_archived,
        workspace_filter,
        workspaces_filter,
        options.tier.as_ref(),
        options.scope_path.as_deref(),
        options.tags.as_deref(),
        options.memory_type.as_ref(),
    )?;

    // Get semantic results (without boost - we'll apply it to the final RRF score)
    let semantic_options = SearchOptions {
        limit: Some(fusion_limit),
        min_score: Some(0.0), // We'll filter after fusion
        tags: options.tags.clone(),
        memory_type: options.memory_type,
        scope: options.scope.clone(),
        filter: options.filter.clone(),
        include_transcripts: options.include_transcripts,
        include_archived: options.include_archived,
        workspace: options.workspace.clone(),
        workspaces: options.workspaces.clone(),
        tier: options.tier,
        scope_path: options.scope_path.clone(),
        global: options.global,
        ..Default::default()
    };
    // Create a config without project boost for sub-search (we'll apply boost to final RRF)
    let no_boost_config = SearchConfig {
        project_context_path: None,
        ..*config
    };
    let semantic_results = semantic_only_search_with_hnsw(
        conn,
        query_embedding,
        fusion_limit,
        0.0,
        &semantic_options,
        &no_boost_config,
        hnsw_index,
    )?;

    // Keep ownership of each hit in its rank map. Avoid searching both
    // candidate lists and cloning a full memory for each fused result.
    let mut keywords: HashMap<_, _> = keyword_results
        .into_iter()
        .enumerate()
        .map(|(i, hit)| (hit.memory.id, (i + 1, hit)))
        .collect();
    let mut vectors: HashMap<_, _> = semantic_results
        .into_iter()
        .enumerate()
        .map(|(i, hit)| (hit.memory.id, (i + 1, hit)))
        .collect();
    let mut ids: Vec<_> = keywords.keys().chain(vectors.keys()).copied().collect();
    ids.sort_unstable();
    ids.dedup();

    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        let keyword = keywords.remove(&id);
        let vector = vectors.remove(&id);
        let contribution = |rank: usize, weight: f32| weight / (config.rrf_k + rank as f32);
        let score = keyword
            .as_ref()
            .map_or(0.0, |(rank, _)| contribution(*rank, config.keyword_weight))
            + vector
                .as_ref()
                .map_or(0.0, |(rank, _)| contribution(*rank, config.semantic_weight));
        if score.is_nan() || min_score.is_nan() || score < min_score * 0.01 {
            continue;
        }
        let keyword_score = keyword.as_ref().map(|(_, hit)| hit.score);
        let semantic_score = vector.as_ref().map(|(_, hit)| hit.score);
        let memory = match (keyword, vector) {
            (Some((_, hit)), _) => hit.memory,
            (None, Some((_, hit))) => hit.memory,
            (None, None) => continue,
        };
        results.push(SearchResult {
            memory,
            score,
            match_info: MatchInfo {
                strategy: SearchStrategy::Hybrid,
                matched_terms: vec![],
                highlights: vec![],
                semantic_score,
                keyword_score,
            },
        });
    }
    // Preserve the original tie-break order: raw RRF, then ascending ID.
    results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    for hit in &mut results {
        hit.score = apply_project_context_boost(&hit.memory, hit.score, config);
    }

    // Re-sort after applying project context boost and truncate to requested limit
    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    results.truncate(limit as usize);

    if options.explain {
        for hit in &mut results {
            if hit.match_info.keyword_score.is_some() {
                hit.match_info.matched_terms =
                    super::bm25::extract_matched_terms(query, &hit.memory.content);
                hit.match_info.highlights =
                    super::bm25::generate_highlights(query, &hit.memory.content);
            }
        }
    }
    Ok(results)
}

#[cfg(test)]
mod sparse_plan;
#[cfg(test)]
mod tests {
    #[test]
    fn semantic_search_preserves_summary_source_in_linear_scan_and_hnsw_hydration() {
        use super::*;
        use crate::embedding::persist_computed_embedding;
        use crate::search::hnsw::{HnswConfig, HnswIndex};
        use crate::search::VectorMetric;
        use crate::storage::queries::create_memory;
        use crate::storage::Storage;
        use crate::types::{CreateMemoryInput, MemoryType};

        let storage = Storage::open_in_memory().unwrap();
        let embedding = [1.0, 0.0, 0.0];
        let mut index = HnswIndex::new(HnswConfig::new(embedding.len(), VectorMetric::Cosine));
        storage
            .with_transaction(|conn| {
                let source = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "original retention source".into(),
                        ..Default::default()
                    },
                )?;
                let summary = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "retention summary".into(),
                        memory_type: MemoryType::Summary,
                        summary_of_id: Some(source.id),
                        ..Default::default()
                    },
                )?;
                assert!(persist_computed_embedding(
                    conn,
                    summary.id,
                    &summary.content,
                    &embedding,
                    "default",
                )?);
                index.insert(summary.id, &embedding);
                let candidates = index.search(&embedding, 1, None);
                assert_eq!(candidates.len(), 1);
                let opts = SearchOptions::default();
                let config = SearchConfig::default();
                let vector = QueryVector {
                    values: &embedding,
                    model: Some("default"),
                };
                let linear = score_current_vectors(
                    conn,
                    None,
                    (vector, VectorMetric::Cosine),
                    1,
                    0.5,
                    &opts,
                    &config,
                )?;
                let hnsw = score_current_vectors(
                    conn,
                    Some(candidates),
                    (vector, VectorMetric::Cosine),
                    1,
                    0.5,
                    &opts,
                    &config,
                )?;
                for hits in [linear, hnsw] {
                    assert_eq!(hits.len(), 1);
                    assert_eq!(hits[0].memory.id, summary.id);
                    assert_eq!(hits[0].memory.summary_of_id, Some(source.id));
                }
                // Between the garden commit and index refresh, reject old candidates.
                conn.execute(
                    "UPDATE memories SET has_embedding=0 WHERE id=?",
                    [summary.id],
                )?;
                assert!(score_current_vectors(
                    conn,
                    Some(index.search(&embedding, 1, None)),
                    (vector, VectorMetric::Cosine),
                    1,
                    0.5,
                    &opts,
                    &config
                )?
                .is_empty());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn hnsw_interposed_read_rejects_pre_rewrite_score() {
        use super::*;
        use crate::embedding::persist_computed_embedding;
        use crate::search::{HnswConfig, HnswIndex, VectorMetric};
        use crate::storage::queries::{create_memory, update_memory};
        use crate::types::{CreateMemoryInput, UpdateMemoryInput};
        let store = crate::storage::Storage::open_in_memory().unwrap();
        let old = [1.0, 0.0];
        let new = [0.0, 1.0];
        let mut graph = HnswIndex::new(HnswConfig::new(2, VectorMetric::Cosine));
        let id = store
            .with_transaction(|conn| {
                let m = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "before".into(),
                        ..Default::default()
                    },
                )?;
                assert!(persist_computed_embedding(
                    conn, m.id, &m.content, &old, "default"
                )?);
                Ok(m.id)
            })
            .unwrap();
        graph.insert(id, &old);
        store
            .with_transaction(|conn| {
                update_memory(
                    conn,
                    id,
                    &UpdateMemoryInput {
                        content: Some("after".into()),
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        assert!(store
            .with_transaction(|conn| persist_computed_embedding(conn, id, "after", &new, "default"))
            .unwrap());
        // Both commits precede both notifications. The graph still scores V1.
        let cfg = SearchConfig {
            hnsw_enabled: true,
            ..Default::default()
        };
        let read = |q: &[f32]| {
            store
                .with_connection(|conn| {
                    semantic_only_search_with_hnsw(
                        conn,
                        QueryVector {
                            values: q,
                            model: Some("default"),
                        },
                        10,
                        0.9,
                        &SearchOptions::default(),
                        &cfg,
                        Some(&graph),
                    )
                })
                .unwrap()
        };
        assert!(read(&old).is_empty(), "new content inherited the old score");
        assert_eq!(read(&new)[0].memory.content, "after");
    }

    #[test]
    fn hnsw_search_widens_the_fetch_so_limit_is_honored_after_filtering() {
        use super::*;
        use crate::search::hnsw::{HnswConfig, HnswIndex};
        use crate::storage::queries::create_memory;
        use crate::storage::Storage;
        use crate::types::CreateMemoryInput;

        let storage = Storage::open_in_memory().expect("storage");
        let mut index = HnswIndex::new(HnswConfig::new(3, crate::search::VectorMetric::Cosine));
        let make = |conn: &Connection, workspace: &str, name: &str, vector: &[f32]| -> i64 {
            let input: CreateMemoryInput = serde_json::from_value(serde_json::json!({
                "content": name, "memory_type": "note", "workspace": workspace
            }))
            .expect("input");
            let id = create_memory(conn, &input).expect("create").id;
            assert!(crate::embedding::persist_computed_embedding(
                conn, id, name, vector, "default"
            )
            .unwrap());
            id
        };

        let (mine, ids) = storage
            .with_connection(|conn| {
                // 20 closer neighbours in another workspace crowd the initial fetch.
                let mut others = Vec::new();
                for i in 0..20 {
                    let id = make(
                        conn,
                        "other",
                        &format!("other {i}"),
                        &[1.0, 0.01 * (i as f32 + 1.0), 0.0],
                    );
                    index.insert(id, &[1.0, 0.01 * (i as f32 + 1.0), 0.0]);
                    others.push(id);
                }
                let near = make(conn, "mine", "mine near", &[1.0, 0.005, 0.0]);
                index.insert(near, &[1.0, 0.005, 0.0]);
                let far = make(conn, "mine", "mine far", &[1.0, 0.5, 0.0]);
                index.insert(far, &[1.0, 0.5, 0.0]);
                Ok((vec![near, far], others))
            })
            .expect("seed");

        let options = SearchOptions {
            workspace: Some("mine".to_string()),
            ..Default::default()
        };
        let config = SearchConfig {
            hnsw_enabled: true,
            ..Default::default()
        };
        let results = storage
            .with_connection(|conn| {
                semantic_only_search_with_hnsw(
                    conn,
                    QueryVector {
                        values: &[1.0, 0.0, 0.0],
                        model: None,
                    },
                    2,
                    0.0,
                    &options,
                    &config,
                    Some(&index),
                )
            })
            .expect("search");

        let found: Vec<i64> = results.iter().map(|r| r.memory.id).collect();
        assert_eq!(found.len(), 2, "limit must be honored: {found:?}");
        assert!(mine.iter().all(|id| found.contains(id)));
        assert!(ids.iter().all(|id| !found.contains(id)));
    }

    #[test]
    fn test_rrf_formula() {
        // RRF score = sum of 1/(k + rank) for each system
        let k = 60.0;
        let rank1 = 1;
        let rank2 = 5;

        let score1 = 1.0 / (k + rank1 as f32);
        let score2 = 1.0 / (k + rank2 as f32);

        // First rank should have higher score
        assert!(score1 > score2);
    }

    #[test]
    fn test_project_context_boost_multiplicative() {
        use super::*;
        let memory = Memory {
            id: 1,
            content: "Some content".to_string(),
            memory_type: crate::types::MemoryType::Note,
            importance: 0.5,
            tags: vec!["project-context".to_string()],
            access_count: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            last_accessed_at: None,
            owner_id: None,
            visibility: crate::types::Visibility::Private,
            version: 1,
            has_embedding: false,
            metadata: {
                let mut m = HashMap::new();
                m.insert(
                    "project_path".to_string(),
                    serde_json::json!("/path/to/repo"),
                );
                m
            },
            scope: crate::types::MemoryScope::Global,
            workspace: "default".to_string(),
            tier: crate::types::MemoryTier::Permanent,
            expires_at: None,
            content_hash: None,
            event_time: None,
            event_duration_seconds: None,
            trigger_pattern: None,
            procedure_success_count: 0,
            procedure_failure_count: 0,
            summary_of_id: None,
            lifecycle_state: crate::types::LifecycleState::Active,
            stability: 1.0,
            media_url: None,
        };

        let config = SearchConfig {
            project_context_path: Some("/path/to/repo".to_string()),
            project_context_boost: 0.2, // 20% boost
            ..Default::default()
        };

        let base_score = 0.0164;
        let boosted = apply_project_context_boost(&memory, base_score, &config);

        // Boosted score should be base_score * 1.2
        let expected = base_score * 1.2;
        assert!((boosted - expected).abs() < 1e-6);
        assert!(boosted > base_score);
        assert!(boosted < base_score * 1.5);
    }

    /// Two-phase vector scan and candidate-ceiling fallback.
    mod two_phase_scan {
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
        use std::sync::{Arc, Mutex};

        use rusqlite::params;
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        use serde_json::json;

        use super::super::*;
        use crate::embedding::persist_computed_embedding;
        use crate::search::hnsw::{HnswCandidate, HnswConfig, HnswIndex};
        use crate::search::VectorMetric;
        use crate::storage::queries::{create_memory, load_tags};
        use crate::storage::Storage;
        use crate::types::{
            CreateMemoryInput, MemoryScope, MemoryTier, MemoryType, StorageConfig, StorageMode,
        };

        const TIMESTAMP: &str = "2026-01-01T00:00:00+00:00";

        fn anonymous(values: &[f32]) -> QueryVector<'_> {
            QueryVector {
                values,
                model: None,
            }
        }

        fn as_json(results: &[SearchResult]) -> serde_json::Value {
            serde_json::to_value(results).unwrap()
        }

        fn ids_of(results: &[SearchResult]) -> Vec<MemoryId> {
            results.iter().map(|hit| hit.memory.id).collect()
        }

        /// Run `search` and return the SQL statements the connection started.
        fn traced<T>(storage: &Storage, search: impl FnOnce(&Connection) -> T) -> (T, Vec<String>) {
            let log = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&log);
            let mut conn = storage.connection();
            conn.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(_, sql) = event {
                        sink.lock().unwrap().push(sql.to_string());
                    }
                }),
            )
            .unwrap();
            let output = search(&conn);
            conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
                .unwrap();
            let statements = log.lock().unwrap().clone();
            (output, statements)
        }

        fn count_containing(statements: &[String], needle: &str) -> usize {
            statements.iter().filter(|sql| sql.contains(needle)).count()
        }

        /// Exact scans carry no candidate list.
        fn exact_scans(statements: &[String]) -> usize {
            statements
                .iter()
                .filter(|sql| sql.contains("current_vector") && !sql.contains("m.id IN (?"))
                .count()
        }

        /// Insert an embedded, tagged memory without the cost of `create_memory`.
        fn insert_embedded(conn: &Connection, workspace: &str, vector: &[f32]) -> MemoryId {
            conn.prepare_cached(
                "INSERT INTO memories (content, workspace, has_embedding, created_at, updated_at)
                 VALUES ('bulk memory', ?1, 1, ?2, ?2)",
            )
            .unwrap()
            .execute(params![workspace, TIMESTAMP])
            .unwrap();
            let id = conn.last_insert_rowid();
            let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
            conn.prepare_cached(
                "INSERT INTO embeddings (memory_id, embedding, model, dimensions)
                 VALUES (?1, ?2, 'default', ?3)",
            )
            .unwrap()
            .execute(params![id, bytes, vector.len() as i64])
            .unwrap();
            conn.prepare_cached("INSERT OR IGNORE INTO tags (name) VALUES ('bulk')")
                .unwrap()
                .execute([])
                .unwrap();
            conn.prepare_cached(
                "INSERT INTO memory_tags (memory_id, tag_id)
                 SELECT ?1, id FROM tags WHERE name = 'bulk'",
            )
            .unwrap()
            .execute([id])
            .unwrap();
            id
        }

        fn unit_vector(angle: f32) -> [f32; 2] {
            [angle.cos(), angle.sin()]
        }

        /// 60 memories over 5 distinct vectors, so ties are the common case.
        fn seed_corpus(conn: &Connection) {
            let vectors: [[f32; 3]; 5] = [
                [1.0, 0.0, 0.0],
                [0.8, 0.6, 0.0],
                [0.0, 1.0, 0.0],
                [0.6, 0.0, 0.8],
                [-1.0, 0.2, 0.0],
            ];
            // Tag IDs follow first use, not the per-memory insertion order.
            let tag_sets: [&[&str]; 4] = [
                &["zeta", "alpha"],
                &["mid", "alpha", "zeta"],
                &[],
                &["project-context", "alpha"],
            ];
            for i in 0..60_usize {
                let project = if i % 8 == 3 { "/repo/a" } else { "/repo/b" };
                let mut metadata = HashMap::from([("rank".to_string(), json!(i % 4))]);
                if i % 3 != 0 {
                    metadata.insert("project_path".to_string(), json!(project));
                }
                if i % 4 == 0 {
                    metadata.insert("scope_path".to_string(), json!("global/org:acme/user:ana"));
                }
                let input = CreateMemoryInput {
                    content: format!("corpus memory {i}"),
                    memory_type: match i % 5 {
                        0 => MemoryType::Todo,
                        1 => MemoryType::TranscriptChunk,
                        _ => MemoryType::Note,
                    },
                    tags: tag_sets[i % 4].iter().map(|tag| tag.to_string()).collect(),
                    metadata,
                    scope: if i % 6 == 0 {
                        MemoryScope::User {
                            user_id: "ana".to_string(),
                        }
                    } else {
                        MemoryScope::Global
                    },
                    workspace: Some(["alpha", "beta", "gamma"][i % 3].to_string()),
                    tier: if i % 7 == 0 {
                        MemoryTier::Daily
                    } else {
                        MemoryTier::Permanent
                    },
                    ..Default::default()
                };
                let id = create_memory(conn, &input).unwrap().id;
                let model = if i % 9 == 0 { "other" } else { "default" };
                let vector = &vectors[(i / 2) % vectors.len()];
                assert!(
                    persist_computed_embedding(conn, id, &input.content, vector, model).unwrap()
                );
            }
            conn.execute(
                "UPDATE memories SET lifecycle_state = 'archived' WHERE id % 10 = 0",
                [],
            )
            .unwrap();
        }

        /// The scan query of 6ec3d717. The correlated subquery and the filters are
        /// spelled out on purpose: built by production code, they would follow any
        /// mistake made there. Only the filter DSL is shared.
        fn original_scan(
            ids: Option<&[MemoryId]>,
            query: QueryVector<'_>,
            options: &SearchOptions,
        ) -> Result<(String, Vec<Box<dyn rusqlite::ToSql>>)> {
            let list = |count: usize| vec!["?"; count].join(", ");
            let mut sql = String::from(
                "SELECT m.id, m.content, m.memory_type, m.importance, m.access_count,
                        m.created_at, m.updated_at, m.last_accessed_at, m.owner_id,
                        m.visibility, m.version, m.has_embedding, m.metadata,
                        m.scope_type, m.scope_id, m.expires_at,
                        m.workspace, m.tier, m.lifecycle_state, m.summary_of_id,
                        (SELECT e.embedding FROM embeddings e WHERE e.memory_id=m.id
                         AND (?1 IS NULL OR e.model = ?1)
                         AND e.dimensions = ?2 AND length(e.embedding)=4*e.dimensions
                        ) AS current_vector
                 FROM memories m
                 WHERE m.valid_to IS NULL AND m.has_embedding = 1
                   AND (m.expires_at IS NULL OR m.expires_at > ?3)",
            );
            let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![
                Box::new(query.model.map(str::to_owned)),
                Box::new(query.values.len() as i64),
                Box::new(Utc::now().to_rfc3339()),
            ];
            if let Some(ids) = ids {
                sql.push_str(&format!(" AND m.id IN ({})", list(ids.len())));
                for &id in ids {
                    params.push(Box::new(id));
                }
            }
            if !options.include_transcripts {
                sql.push_str(" AND m.memory_type != 'transcript_chunk'");
            }
            if !options.include_archived {
                sql.push_str(" AND (m.lifecycle_state IS NULL OR m.lifecycle_state != 'archived')");
            }
            if let Some(filter) = &options.filter {
                let mut builder = SqlBuilder::new();
                let filter_sql = builder.build_filter(&parse_filter(filter)?)?;
                sql.push_str(&format!(" AND {filter_sql}"));
                params.extend(builder.take_params());
            } else {
                if let Some(tags) = options.tags.as_ref().filter(|tags| !tags.is_empty()) {
                    sql.push_str(&format!(
                        " AND m.id IN (
                            SELECT mt.memory_id FROM memory_tags mt
                            JOIN tags t ON mt.tag_id = t.id
                            WHERE t.name IN ({}))",
                        list(tags.len())
                    ));
                    for tag in tags {
                        params.push(Box::new(tag.clone()));
                    }
                }
                if let Some(memory_type) = &options.memory_type {
                    sql.push_str(" AND m.memory_type = ?");
                    params.push(Box::new(memory_type.as_str().to_string()));
                }
            }
            if let Some(scope) = &options.scope {
                sql.push_str(" AND m.scope_type = ?");
                params.push(Box::new(scope.scope_type().to_string()));
                if let Some(scope_id) = scope.scope_id() {
                    sql.push_str(" AND m.scope_id = ?");
                    params.push(Box::new(scope_id.to_string()));
                } else {
                    sql.push_str(" AND m.scope_id IS NULL");
                }
            }
            if !options.global {
                if let Some(workspace) = &options.workspace {
                    sql.push_str(" AND m.workspace = ?");
                    params.push(Box::new(workspace.clone()));
                } else if let Some(names) = options.workspaces.as_ref().filter(|n| !n.is_empty()) {
                    sql.push_str(&format!(" AND m.workspace IN ({})", list(names.len())));
                    for name in names {
                        params.push(Box::new(name.clone()));
                    }
                }
            }
            if let Some(tier) = &options.tier {
                sql.push_str(&format!(" AND m.tier = '{}'", tier.as_str()));
            }
            if let Some(path) = &options.scope_path {
                let escaped = path.replace('%', "\\%").replace('_', "\\_");
                sql.push_str(" AND (m.scope_path = ? OR m.scope_path LIKE ? ESCAPE '\\')");
                params.push(Box::new(path.clone()));
                params.push(Box::new(format!("{escaped}/%")));
            }
            Ok((sql, params))
        }

        /// The previous algorithm: hydrate every row with `load_tags`, stable
        /// sort the whole set, truncate last. It reads and decodes each vector
        /// into its own allocations, without the production decoders.
        fn naive_scan(
            conn: &Connection,
            ids: Option<&[MemoryId]>,
            (query, metric): (QueryVector<'_>, VectorMetric),
            limit: i64,
            min_score: f32,
            options: &SearchOptions,
            config: &SearchConfig,
        ) -> Result<Vec<SearchResult>> {
            let (sql, params) = original_scan(ids, query, options)?;
            let bound: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(bound.as_slice())?;
            let mut scored = Vec::new();
            while let Some(row) = rows.next()? {
                // NULL means no valid vector; a non-BLOB value is a typed error.
                let Some(bytes) = row.get::<_, Option<Vec<u8>>>("current_vector")? else {
                    continue;
                };
                if bytes.len() != 4 * query.values.len() {
                    continue;
                }
                let vector: Vec<f32> = bytes
                    .chunks_exact(4)
                    .map(|b| f32::from_bits(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
                    .collect();
                let similarity = metric.similarity(query.values, &vector);
                if similarity.is_finite() && similarity >= min_score {
                    let mut memory = memory_from_row(row)?;
                    memory.tags = load_tags(conn, memory.id)?;
                    let score = apply_project_context_boost(&memory, similarity, config);
                    scored.push(SearchResult {
                        memory,
                        score,
                        match_info: MatchInfo {
                            strategy: SearchStrategy::SemanticOnly,
                            matched_terms: vec![],
                            highlights: vec![],
                            semantic_score: Some(similarity),
                            keyword_score: None,
                        },
                    });
                }
            }
            scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
            scored.truncate(limit as usize);
            Ok(scored)
        }

        /// The production scan, with the arguments of [`naive_scan`].
        fn production_scan(
            conn: &Connection,
            ids: Option<&[MemoryId]>,
            query: (QueryVector<'_>, VectorMetric),
            limit: i64,
            min_score: f32,
            options: &SearchOptions,
            config: &SearchConfig,
        ) -> Result<Vec<SearchResult>> {
            let candidates = ids.map(|ids| {
                ids.iter()
                    .map(|&id| HnswCandidate {
                        id,
                        distance: 0.0,
                        similarity: 0.0,
                    })
                    .collect()
            });
            score_current_vectors(conn, candidates, query, limit, min_score, options, config)
        }

        /// IDs in order with the exact bits of both scores.
        fn score_bits(hits: &[SearchResult]) -> Vec<(MemoryId, u32, Option<u32>)> {
            hits.iter()
                .map(|hit| {
                    let semantic = hit.match_info.semantic_score.map(f32::to_bits);
                    (hit.memory.id, hit.score.to_bits(), semantic)
                })
                .collect()
        }

        /// JSON covers content, tags and metadata, but 0.0 equals -0.0 in it.
        fn assert_same(actual: &[SearchResult], expected: &[SearchResult], context: &str) {
            assert_eq!(score_bits(actual), score_bits(expected), "{context}");
            assert_eq!(as_json(actual), as_json(expected), "{context}");
        }

        fn filter_cases() -> Vec<(&'static str, SearchOptions)> {
            let base = SearchOptions::default;
            vec![
                ("none", base()),
                (
                    "workspace",
                    SearchOptions {
                        workspace: Some("beta".to_string()),
                        ..base()
                    },
                ),
                (
                    "workspaces",
                    SearchOptions {
                        workspaces: Some(vec!["alpha".to_string(), "gamma".to_string()]),
                        ..base()
                    },
                ),
                (
                    "global",
                    SearchOptions {
                        workspace: Some("beta".to_string()),
                        global: true,
                        ..base()
                    },
                ),
                (
                    "tags",
                    SearchOptions {
                        tags: Some(vec!["mid".to_string(), "project-context".to_string()]),
                        ..base()
                    },
                ),
                (
                    "memory_type",
                    SearchOptions {
                        memory_type: Some(MemoryType::Todo),
                        ..base()
                    },
                ),
                (
                    "filter",
                    SearchOptions {
                        filter: Some(json!({"metadata.rank": {"gte": 2}})),
                        ..base()
                    },
                ),
                (
                    // Most of these memories have several tags: none may repeat.
                    "tagged",
                    SearchOptions {
                        filter: Some(json!({"tags": {"exists": true}})),
                        ..base()
                    },
                ),
                (
                    "tier",
                    SearchOptions {
                        tier: Some(MemoryTier::Daily),
                        ..base()
                    },
                ),
                (
                    "scope",
                    SearchOptions {
                        scope: Some(MemoryScope::User {
                            user_id: "ana".to_string(),
                        }),
                        ..base()
                    },
                ),
                (
                    "scope_path",
                    SearchOptions {
                        scope_path: Some("global/org:acme".to_string()),
                        ..base()
                    },
                ),
                (
                    "transcripts and archived",
                    SearchOptions {
                        include_transcripts: true,
                        include_archived: true,
                        ..base()
                    },
                ),
                (
                    "tags, type, workspace and tier",
                    SearchOptions {
                        tags: Some(vec!["alpha".to_string()]),
                        memory_type: Some(MemoryType::Note),
                        workspace: Some("alpha".to_string()),
                        tier: Some(MemoryTier::Permanent),
                        ..base()
                    },
                ),
                (
                    // `created_at` also exists in `embeddings`. The DSL takes
                    // precedence over `tags`, so the absent tag has no effect.
                    "nested filter, workspaces, scope and tier",
                    SearchOptions {
                        filter: Some(json!({"AND": [
                            {"metadata.rank": {"gte": 1}},
                            {"created_at": {"gt": "2000-01-01"}},
                            {"OR": [
                                {"tags": {"contains": "project-context"}},
                                {"workspace": {"eq": "beta"}}
                            ]}
                        ]})),
                        tags: Some(vec!["absent".to_string()]),
                        workspaces: Some(vec!["alpha".to_string(), "beta".to_string()]),
                        scope: Some(MemoryScope::Global),
                        tier: Some(MemoryTier::Permanent),
                        ..base()
                    },
                ),
            ]
        }

        #[test]
        fn matches_the_naive_scan_for_every_filter_limit_and_boost() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| {
                    seed_corpus(conn);
                    Ok(())
                })
                .unwrap();
            let values = [1.0, 0.1, 0.0];
            let plain = SearchConfig::default();
            let boosted = SearchConfig {
                project_context_path: Some("/repo/a".to_string()),
                ..Default::default()
            };
            let conn = storage.connection();
            let scan = |ids: Option<&[MemoryId]>, query, limit, min, options: &_, config: &_| {
                let query = (query, VectorMetric::Cosine);
                production_scan(&conn, ids, query, limit, min, options, config).unwrap()
            };
            let naive = |ids: Option<&[MemoryId]>, query, limit, min, options: &_, config: &_| {
                let query = (query, VectorMetric::Cosine);
                naive_scan(&conn, ids, query, limit, min, options, config).unwrap()
            };

            for (name, options) in filter_cases() {
                for config in [&plain, &boosted] {
                    for model in [None, Some("default")] {
                        let query = QueryVector {
                            values: &values,
                            model,
                        };
                        for min_score in [0.0, 0.5] {
                            for limit in [0, 1, 2, 5, 17, 1000] {
                                let expected =
                                    naive(None, query, limit, min_score, &options, config);
                                let actual = scan(None, query, limit, min_score, &options, config);
                                let context = format!(
                                    "{name}, model {model:?}, min {min_score}, limit {limit}"
                                );
                                assert_same(&actual, &expected, &context);
                            }
                        }
                        let all = scan(None, query, 1000, 0.0, &options, config);
                        assert!(!all.is_empty(), "case {name} must exercise the scan");
                    }
                }
            }

            let options = SearchOptions::default();
            let query = anonymous(&values);
            let all = scan(None, query, 1000, 0.0, &options, &plain);
            assert!(
                all.windows(2).any(|pair| pair[0].score == pair[1].score),
                "the corpus must produce ties"
            );
            let with_boost = scan(None, query, 1000, 0.0, &options, &boosted);
            let is_boosted = |hit: &SearchResult| Some(hit.score) != hit.match_info.semantic_score;
            assert!(with_boost.iter().any(is_boosted));

            // ANN candidates go through the same two phases.
            let ids: Vec<MemoryId> = (1..=60).rev().filter(|id| id % 2 == 0).collect();
            let expected = naive(Some(&ids), query, 7, 0.0, &options, &boosted);
            let actual = scan(Some(&ids), query, 7, 0.0, &options, &boosted);
            assert_same(&actual, &expected, "ANN candidates");

            // The boost compares the tag byte by byte although `tags` is NOCASE.
            conn.execute(
                "UPDATE tags SET name = 'Project-Context' WHERE name = 'project-context'",
                [],
            )
            .unwrap();
            let expected = naive(None, query, 1000, 0.0, &options, &boosted);
            let actual = scan(None, query, 1000, 0.0, &options, &boosted);
            assert_same(&actual, &expected, "tag in another case");
            assert!(!actual.iter().any(is_boosted));
        }

        /// Insert a memory under an explicit ID. Its embedding is dated 2030: a
        /// filter that read `created_at` from `embeddings` would change results.
        fn insert_row(
            conn: &Connection,
            id: MemoryId,
            workspace: &str,
            created_at: &str,
            vector: &[f32],
        ) {
            conn.execute(
                "INSERT INTO memories
                     (id, content, workspace, has_embedding, created_at, updated_at)
                 VALUES (?1, 'row', ?2, 1, ?3, ?3)",
                params![id, workspace, created_at],
            )
            .unwrap();
            let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
            conn.execute(
                "INSERT INTO embeddings (memory_id, embedding, model, dimensions, created_at)
                 VALUES (?1, ?2, 'default', ?3, '2030-01-01T00:00:00+00:00')",
                params![id, bytes, vector.len() as i64],
            )
            .unwrap();
        }

        #[test]
        fn exact_ties_keep_the_original_order_when_a_limit_or_page_cuts_them() {
            // Insertion, ID and date orders all differ. Powers of two scale the
            // tied vectors without changing one bit of their cosine, and memory 5
            // underflows to -0.0, which must tie with 0.0.
            let rows: [(MemoryId, u32, [f32; 2]); 10] = [
                (40, 6, [1.0, 1.0]),
                (7, 3, [2.0, 2.0]),
                (90, 9, [0.0, 3.0]),
                (23, 8, [4.0, 4.0]),
                (61, 2, [1.0, 0.0]),
                (88, 1, [1.0, 1.0]),
                (5, 10, [-1e-30, 1e18]),
                (15, 4, [2.0, 2.0]),
                (2, 7, [0.0, 1.0]),
                (30, 5, [4.0, 4.0]),
            ];
            let by_id: [MemoryId; 10] = [61, 7, 15, 23, 30, 40, 88, 2, 5, 90];
            let storage = Storage::open_in_memory().unwrap();
            let conn = storage.connection();
            for (id, day, vector) in rows {
                let created_at = format!("2026-01-{day:02}T00:00:00+00:00");
                insert_row(&conn, id, "ws", &created_at, &vector);
            }
            // Whichever workspace index the planner picks, it is not in ID order.
            conn.execute("UPDATE memories SET scope_id = created_at", [])
                .unwrap();

            let values = [1.0, 0.0];
            let query = (anonymous(&values), VectorMetric::Cosine);
            let config = SearchConfig::default();
            let dated = SearchOptions {
                filter: Some(json!({"AND": [
                    {"created_at": {"lt": "2026-01-09"}},
                    {"workspace": {"eq": "ws"}}
                ]})),
                ..Default::default()
            };
            let mut candidates = by_id;
            candidates.reverse();
            for (name, options, matching) in [
                ("none", SearchOptions::default(), 10_usize),
                ("workspace", in_workspace("ws"), 10),
                ("filter", dated, 8),
            ] {
                for ids in [None, Some(&candidates[..])] {
                    for limit in 1..=11 {
                        let context = format!("{name}, {ids:?}, limit {limit}");
                        let expected =
                            naive_scan(&conn, ids, query, limit, 0.0, &options, &config).unwrap();
                        let actual =
                            production_scan(&conn, ids, query, limit, 0.0, &options, &config)
                                .unwrap();
                        assert_eq!(actual.len(), matching.min(limit as usize), "{context}");
                        assert_same(&actual, &expected, &context);
                    }
                }

                let expected =
                    naive_scan(&conn, None, query, 1000, 0.0, &options, &config).unwrap();
                match name {
                    "none" => {
                        assert_eq!(ids_of(&expected), by_id);
                        assert_eq!(expected[8].score.to_bits(), (-0.0_f32).to_bits());
                    }
                    "workspace" => assert_ne!(ids_of(&expected), by_id, "ties follow the index"),
                    _ => {}
                }
                let mut paged = Vec::new();
                for page in 0..4 {
                    let options = SearchOptions {
                        limit: Some(3),
                        offset: Some(page * 3),
                        min_score: Some(0.0),
                        strategy: Some(SearchStrategy::SemanticOnly),
                        ..options.clone()
                    };
                    paged.extend(
                        hybrid_search(&conn, "", Some(&values), &options, &config).unwrap(),
                    );
                }
                assert_same(&paged, &expected, name);
            }
        }

        #[test]
        fn only_valid_vectors_of_live_memories_are_scored() {
            let storage = Storage::open_in_memory().unwrap();
            let conn = storage.connection();
            for id in 1..=17 {
                insert_row(&conn, id, "default", TIMESTAMP, &[1.0, 0.0]);
            }
            // 1 and 17 stay untouched, so rejected rows sit between valid ones.
            conn.execute_batch(
                "UPDATE memories SET has_embedding = 0 WHERE id = 2;
                 DELETE FROM embeddings WHERE memory_id = 3;
                 UPDATE memories SET valid_to = '2026-01-02T00:00:00+00:00' WHERE id = 4;
                 UPDATE memories SET expires_at = '2026-01-02T00:00:00+00:00' WHERE id = 5;
                 UPDATE memories SET expires_at = '2999-01-01T00:00:00+00:00' WHERE id = 6;
                 UPDATE memories SET lifecycle_state = NULL WHERE id = 7;
                 UPDATE embeddings SET model = 'other' WHERE memory_id = 8;
                 UPDATE embeddings SET model = 'DEFAULT' WHERE memory_id = 9;
                 UPDATE embeddings SET dimensions = 3 WHERE memory_id = 10;
                 UPDATE embeddings SET embedding = zeroblob(12) WHERE memory_id = 11;
                 UPDATE embeddings SET embedding = zeroblob(7) WHERE memory_id = 12;
                 UPDATE embeddings SET embedding = x'' WHERE memory_id = 13;
                 UPDATE memories SET lifecycle_state = 'archived' WHERE id = 14;
                 UPDATE memories SET memory_type = 'transcript_chunk' WHERE id = 15;
                 UPDATE embeddings SET embedding = x'0000C07F00000000' WHERE memory_id = 16;",
            )
            .unwrap();

            let everything = SearchOptions {
                include_archived: true,
                include_transcripts: true,
                ..Default::default()
            };
            let live = SearchOptions::default();
            let cases: [(&[f32], Option<&str>, &SearchOptions, &[MemoryId]); 5] = [
                (&[1.0, 0.0], None, &live, &[1, 6, 7, 8, 9, 17]),
                (&[1.0, 0.0], Some("default"), &live, &[1, 6, 7, 17]),
                (
                    &[1.0, 0.0],
                    Some("default"),
                    &everything,
                    &[1, 6, 7, 14, 15, 17],
                ),
                (&[1.0, 0.0], Some("absent"), &live, &[]),
                // 10 declares 3 dimensions but holds 2; 11 holds 3 but declares 2.
                (&[1.0, 0.0, 0.0], None, &everything, &[]),
            ];
            let config = SearchConfig::default();
            for (values, model, options, ids) in cases {
                let query = (QueryVector { values, model }, VectorMetric::Cosine);
                let actual =
                    production_scan(&conn, None, query, 1000, -1.0, options, &config).unwrap();
                let expected =
                    naive_scan(&conn, None, query, 1000, -1.0, options, &config).unwrap();
                assert_eq!(ids_of(&actual), ids, "{model:?}, {values:?}");
                assert_same(&actual, &expected, "live memories");
            }
        }

        #[test]
        fn each_score_comes_from_the_vector_of_its_own_row() {
            // One eight-lane block plus a remainder. A query of ones makes the dot
            // product of a one-hot vector equal to its value: the memory ID.
            const DIM: usize = 11;
            let storage = Storage::open_in_memory().unwrap();
            let conn = storage.connection();
            for id in 1..=40_i64 {
                let mut vector = [0.0_f32; DIM];
                vector[id as usize * 3 % DIM] = id as f32;
                if id % 8 == 0 {
                    // Decoded, then rejected because the score is not finite.
                    vector = [f32::NAN; DIM];
                }
                insert_row(&conn, id, "default", TIMESTAMP, &vector);
            }
            // Rejected before decoding: one component short.
            conn.execute(
                "UPDATE embeddings SET embedding = zeroblob(?1) WHERE memory_id % 8 = 4",
                [(DIM as i64 - 1) * 4],
            )
            .unwrap();

            let ones = [1.0_f32; DIM];
            let options = SearchOptions::default();
            let config = SearchConfig::default();
            let query = (anonymous(&ones), VectorMetric::DotProduct);
            for limit in [5, 1000] {
                let hits =
                    production_scan(&conn, None, query, limit, 0.0, &options, &config).unwrap();
                let expected: Vec<_> = (1..=40_i64)
                    .rev()
                    .filter(|id| id % 4 != 0)
                    .take(limit as usize)
                    .map(|id| (id, (id as f32).to_bits(), Some((id as f32).to_bits())))
                    .collect();
                assert_eq!(score_bits(&hits), expected, "limit {limit}");
            }
            // Values with no short binary form, against the reference decoder.
            let uneven: [f32; DIM] = std::array::from_fn(|i| 1.0 / (i as f32 + 3.0));
            for metric in [VectorMetric::Cosine, VectorMetric::Euclidean] {
                let query = (anonymous(&uneven), metric);
                let actual =
                    production_scan(&conn, None, query, 1000, -1.0, &options, &config).unwrap();
                let expected =
                    naive_scan(&conn, None, query, 1000, -1.0, &options, &config).unwrap();
                assert_eq!(actual.len(), 30);
                assert_same(&actual, &expected, &format!("{metric:?}"));
            }
        }

        #[test]
        fn non_blob_vectors_fail_only_when_their_length_matches_the_dimension() {
            use rusqlite::types::{Type, Value};
            use rusqlite::Error::InvalidColumnType;

            // SQLite's length() counts bytes in a BLOB, but characters in TEXT and
            // in the text form of a number. Two dimensions need a length of 8.
            let text = |value: &str| Value::Text(value.to_string());
            let cases = [
                (text("12345678"), Some(Type::Text)),
                (text("éééééééé"), Some(Type::Text)),
                (text("éééé"), None),
                (Value::Integer(12_345_678), Some(Type::Integer)),
                (Value::Integer(7), None),
                (Value::Real(1234.125), Some(Type::Real)),
                (Value::Real(0.5), None),
            ];
            let outcome = |result: Result<Vec<SearchResult>>| match result {
                Ok(hits) => Ok(ids_of(&hits)),
                Err(EngramError::Database(InvalidColumnType(index, name, kind))) => {
                    Err((index, name, kind.to_string()))
                }
                Err(other) => panic!("unexpected error: {other}"),
            };

            let storage = Storage::open_in_memory().unwrap();
            let conn = storage.connection();
            for (id, workspace) in [(1, "clean"), (2, "dirty"), (3, "clean")] {
                insert_row(&conn, id, workspace, TIMESTAMP, &[1.0, 0.0]);
            }
            conn.execute(
                "UPDATE embeddings SET model = 'other' WHERE memory_id = 2",
                [],
            )
            .unwrap();
            let valid: &[MemoryId] = &[1, 3];
            let values = [1.0, 0.0];
            let everywhere = SearchOptions::default();
            let config = SearchConfig::default();
            for (stored, failure) in cases {
                conn.execute(
                    "UPDATE embeddings SET embedding = ?1 WHERE memory_id = 2",
                    params![stored],
                )
                .unwrap();
                let any = (anonymous(&values), VectorMetric::Cosine);
                for limit in [1, 2] {
                    let expected = match &failure {
                        Some(kind) => Err((1, "current_vector".to_string(), kind.to_string())),
                        None => Ok(valid[..limit as usize].to_vec()),
                    };
                    let actual =
                        production_scan(&conn, None, any, limit, 0.0, &everywhere, &config);
                    assert_eq!(outcome(actual), expected, "{stored:?}, limit {limit}");
                    assert!(conn.is_autocommit(), "a failure must close the snapshot");
                    // The reference selects more columns: only the index differs.
                    let original = naive_scan(&conn, None, any, limit, 0.0, &everywhere, &config);
                    let original = outcome(original).map_err(|(_, name, kind)| (1, name, kind));
                    assert_eq!(original, expected, "reference, {stored:?}, limit {limit}");
                }

                // A bad vector that the search does not read cannot break it.
                let default_model = QueryVector {
                    values: &values,
                    model: Some("default"),
                };
                let by_model = (default_model, VectorMetric::Cosine);
                let clean = in_workspace("clean");
                for (query, options, limit, ids) in [
                    (any, &clean, 5, valid),
                    (by_model, &everywhere, 5, valid),
                    (any, &everywhere, 0, &valid[..0]),
                ] {
                    let hits =
                        production_scan(&conn, None, query, limit, 0.0, options, &config).unwrap();
                    assert_eq!(ids_of(&hits), ids, "{stored:?}, limit {limit}");
                }
            }
        }

        /// The steps of a query plan, in the order SQLite reports them.
        fn query_plan(conn: &Connection, scan: &VectorScan) -> Vec<String> {
            let mut stmt = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {}", scan.sql))
                .unwrap();
            let mut rows = stmt.query(scan.param_refs().as_slice()).unwrap();
            let mut steps = Vec::new();
            while let Some(row) = rows.next().unwrap() {
                steps.push(row.get("detail").unwrap());
            }
            steps
        }

        /// SQLite writes "SCAN m", or "SCAN TABLE memories AS m" before 3.36.
        fn reads_table(step: &str, table: &str, alias: &str) -> bool {
            let mut words = step.split_whitespace();
            matches!(words.next(), Some("SCAN" | "SEARCH"))
                && words.take(4).any(|word| word == table || word == alias)
        }

        #[test]
        fn vectors_are_read_by_key_and_ties_keep_the_original_order() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| {
                    seed_corpus(conn);
                    // Make every similarity tie so a change of row order is observable.
                    conn.execute("UPDATE embeddings SET embedding = (SELECT embedding FROM embeddings WHERE memory_id = 1)", [])?;
                    Ok(())
                })
                .unwrap();
            let query = QueryVector {
                values: &[1.0, 0.1, 0.0],
                model: Some("default"),
            };
            let plain = SearchConfig::default();
            let boosted = SearchConfig {
                project_context_path: Some("/repo/a".to_string()),
                ..Default::default()
            };
            // Short lists compete with the workspace indexes for access to `memories`.
            let candidates: [MemoryId; 16] =
                [30, 4, 11, 47, 25, 2, 58, 13, 36, 7, 41, 19, 52, 9, 22, 60];
            // Statistics of a nearly empty `embeddings` must change neither the
            // lookup by key nor the order of ties.
            for few_vectors in [false, true] {
                if few_vectors {
                    // IDs 5, 8 and 11 are eligible in beta. ID 4 also lets
                    // the short candidate lists exercise a tie across workspaces.
                    storage
                        .connection()
                        .execute_batch(
                            "DELETE FROM embeddings WHERE memory_id NOT IN (4, 5, 8, 11); ANALYZE;",
                        )
                        .unwrap();
                }
                for (name, options) in filter_cases() {
                    for (config, ids) in [
                        (&plain, None),
                        (&plain, Some(&candidates[..1])),
                        (&plain, Some(&candidates[..2])),
                        (&plain, Some(&candidates[..3])),
                        (&plain, Some(&candidates[..5])),
                        (&plain, Some(&candidates[..])),
                        (&boosted, None),
                    ] {
                        let conn = storage.connection();
                        let columns = if config.project_context_path.is_some() {
                            BOOSTED_RANKING_COLUMNS
                        } else {
                            RANKING_COLUMNS
                        };
                        let scan = build_vector_scan(columns, ids, query, &options).unwrap();
                        let steps = query_plan(&conn, &scan);
                        let context = format!("{name}, {ids:?}, {few_vectors}: {steps:#?}");
                        let of_memories = |step: &&String| reads_table(step, "memories", "m");
                        let of_vectors = |step: &&String| reads_table(step, "embeddings", "e");
                        let by_key = |step: &String| step.contains("PRIMARY KEY");
                        assert!(steps.iter().any(|step| of_memories(&step)), "{context}");
                        assert!(steps.iter().any(|step| of_vectors(&step)), "{context}");
                        assert!(steps.iter().filter(of_vectors).all(by_key), "{context}");

                        // A rowid probe and a lookup by (type, rowid) can yield
                        // identical ordering. Compare the actual rows, not index names.
                        let metric = (query, VectorMetric::Cosine);
                        let actual =
                            production_scan(&conn, ids, metric, 60, 0.0, &options, config).unwrap();
                        let expected =
                            naive_scan(&conn, ids, metric, 60, 0.0, &options, config).unwrap();
                        if few_vectors && name == "workspace" && ids.is_none() {
                            assert_eq!(expected.len(), 3, "{context}");
                            assert!(
                                expected.iter().all(|hit| hit.score == expected[0].score),
                                "{context}"
                            );
                        }
                        assert_same(&actual, &expected, &context);
                    }
                }
            }
        }

        #[test]
        fn hydration_queries_depend_on_the_limit_not_on_the_corpus() {
            for total in [40_usize, 900] {
                let storage = Storage::open_in_memory().unwrap();
                storage
                    .with_transaction(|conn| {
                        for i in 0..total {
                            insert_embedded(conn, "default", &unit_vector(i as f32 * 0.001));
                        }
                        Ok(())
                    })
                    .unwrap();
                let search = |limit: i64| {
                    traced(&storage, |conn| {
                        score_current_vectors(
                            conn,
                            None,
                            (anonymous(&[1.0, 0.0]), VectorMetric::Cosine),
                            limit,
                            0.0,
                            &SearchOptions::default(),
                            &SearchConfig::default(),
                        )
                        .unwrap()
                    })
                };

                let (hits, statements) = search(10);
                assert_eq!(hits.len(), 10);
                assert_eq!(count_containing(&statements, "memory_tags"), 1);
                assert_eq!(count_containing(&statements, "m.content"), 1);

                if total > HYDRATION_CHUNK {
                    let (hits, statements) = search(HYDRATION_CHUNK as i64 + 1);
                    assert_eq!(hits.len(), HYDRATION_CHUNK + 1);
                    assert!(hits.iter().all(|hit| hit.memory.tags == ["bulk"]));
                    assert_eq!(count_containing(&statements, "memory_tags"), 2);
                }
            }
        }

        #[test]
        fn finalists_are_hydrated_from_the_snapshot_that_scored_them() {
            let dir = tempfile::tempdir().unwrap();
            let config = StorageConfig {
                db_path: dir.path().join("snapshot.db").to_string_lossy().to_string(),
                storage_mode: StorageMode::Local,
                cloud_uri: None,
                encrypt_cloud: false,
                confidence_half_life_days: 30.0,
                auto_sync: false,
                sync_debounce_ms: 5000,
            };
            let reader = Storage::open(config.clone()).unwrap();
            let writer = Storage::open(config).unwrap();
            let id = reader
                .with_transaction(|conn| Ok(insert_embedded(conn, "default", &[1.0, 0.0])))
                .unwrap();

            let search = |conn: &Connection| {
                score_current_vectors(
                    conn,
                    None,
                    (anonymous(&[1.0, 0.0]), VectorMetric::Cosine),
                    5,
                    0.0,
                    &SearchOptions::default(),
                    &SearchConfig::default(),
                )
                .unwrap()
            };

            // Commit from a second connection right before hydration starts.
            let committed = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&committed);
            let mut conn = reader.connection();
            conn.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    let TraceEvent::Stmt(_, sql) = event else {
                        return;
                    };
                    if !sql.contains("m.content") || flag.load(AtomicOrdering::SeqCst) {
                        return;
                    }
                    let rewritten = [0.0_f32.to_le_bytes(), 1.0_f32.to_le_bytes()].concat();
                    let result = writer.with_transaction(|conn| {
                        conn.execute("UPDATE memories SET content = 'after' WHERE id = ?1", [id])?;
                        conn.execute(
                            "UPDATE embeddings SET embedding = ?1 WHERE memory_id = ?2",
                            params![rewritten, id],
                        )?;
                        Ok(())
                    });
                    flag.store(result.is_ok(), AtomicOrdering::SeqCst);
                }),
            )
            .unwrap();
            let during = search(&conn);
            conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
                .unwrap();

            assert!(
                committed.load(AtomicOrdering::SeqCst),
                "the other connection must commit between the phases"
            );
            assert_eq!(during[0].memory.content, "bulk memory");
            assert_eq!(during[0].score, 1.0);
            assert!(conn.is_autocommit(), "the read snapshot must be closed");

            let after = search(&conn);
            assert_eq!(after[0].memory.content, "after");
            assert_eq!(after[0].score, 0.0);
        }

        #[test]
        fn read_snapshot_is_deferred_and_reuses_an_open_transaction() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| Ok(insert_embedded(conn, "default", &[1.0, 0.0])))
                .unwrap();
            let search = |conn: &Connection| {
                score_current_vectors(
                    conn,
                    None,
                    (anonymous(&[1.0, 0.0]), VectorMetric::Cosine),
                    5,
                    0.0,
                    &SearchOptions::default(),
                    &SearchConfig::default(),
                )
                .unwrap()
            };

            let (hits, statements) = traced(&storage, search);
            assert_eq!(hits.len(), 1);
            assert_eq!(count_containing(&statements, "BEGIN DEFERRED"), 1);
            assert_eq!(count_containing(&statements, "BEGIN IMMEDIATE"), 0);
            assert!(storage.connection().is_autocommit());

            storage.connection().execute_batch("BEGIN").unwrap();
            let (hits, statements) = traced(&storage, search);
            assert_eq!(hits.len(), 1);
            assert_eq!(count_containing(&statements, "BEGIN"), 0);
            assert_eq!(count_containing(&statements, "COMMIT"), 0);
            assert!(
                !storage.connection().is_autocommit(),
                "the caller's transaction must stay open"
            );
            storage.connection().execute_batch("ROLLBACK").unwrap();
        }

        #[test]
        fn partial_results_at_the_candidate_ceiling_match_the_exact_scan() {
            // Points along an arc: one eligible neighbour at the query, more
            // foreign ones than the ceiling, then four eligible ones behind.
            let foreign = HNSW_MAX_CANDIDATES + 8;
            let total = foreign + 5;
            let vectors: Vec<[f32; 2]> = (0..total)
                .map(|slot| unit_vector(3.0 * slot as f32 / total as f32))
                .collect();
            let is_mine = |slot: usize| slot == 0 || slot > foreign;
            let storage = Storage::open_in_memory().unwrap();
            let ids: Vec<MemoryId> = storage
                .with_transaction(|conn| {
                    Ok(vectors
                        .iter()
                        .enumerate()
                        .map(|(slot, vector)| {
                            let workspace = if is_mine(slot) { "mine" } else { "other" };
                            insert_embedded(conn, workspace, vector)
                        })
                        .collect())
                })
                .unwrap();
            let mine: Vec<MemoryId> = ids
                .iter()
                .enumerate()
                .filter(|(slot, _)| is_mine(*slot))
                .map(|(_, &id)| id)
                .collect();

            let query = [1.0, 0.0];
            let options = SearchOptions {
                workspace: Some("mine".to_string()),
                ..Default::default()
            };
            let config = SearchConfig {
                hnsw_enabled: true,
                ..Default::default()
            };
            // Euclidean proves the fallback keeps the scale of the index.
            for metric in [VectorMetric::Cosine, VectorMetric::Euclidean] {
                // A sparse graph keeps the test fast; an arc needs no more.
                let mut index = HnswIndex::new(HnswConfig {
                    m: 8,
                    m_max0: 16,
                    ef_construction: 16,
                    ..HnswConfig::new(2, metric)
                });
                for (&id, vector) in ids.iter().zip(&vectors) {
                    index.insert(id, vector);
                }
                let ceiling = index.search(&query, HNSW_MAX_CANDIDATES, None);
                assert_eq!(ceiling.len(), HNSW_MAX_CANDIDATES);
                let reachable = ceiling.iter().filter(|hit| mine.contains(&hit.id)).count();
                assert_eq!(reachable, 1, "the ceiling must hide eligible memories");

                for depth in [5, 400] {
                    let exact = score_current_vectors(
                        &storage.connection(),
                        None,
                        (anonymous(&query), metric),
                        depth,
                        -1.0,
                        &options,
                        &config,
                    )
                    .unwrap();
                    let (hits, statements) = traced(&storage, |conn| {
                        semantic_only_search_with_hnsw(
                            conn,
                            anonymous(&query),
                            depth,
                            -1.0,
                            &options,
                            &config,
                            Some(&index),
                        )
                        .unwrap()
                    });
                    assert_eq!(ids_of(&hits), mine, "{metric:?}");
                    assert_eq!(as_json(&hits), as_json(&exact), "{metric:?}");
                    assert_eq!(exact_scans(&statements), 1);
                    assert_eq!(count_containing(&statements, "m.content"), 1);
                    assert_eq!(count_containing(&statements, "memory_tags"), 1);
                }
            }
        }

        #[test]
        fn no_exact_scan_when_every_live_vector_was_examined() {
            let storage = Storage::open_in_memory().unwrap();
            let mut index = HnswIndex::new(HnswConfig::new(2, VectorMetric::Cosine));
            let mut mine = Vec::new();
            storage
                .with_transaction(|conn| {
                    for slot in 0..30_usize {
                        let vector = unit_vector(slot as f32 * 0.05);
                        let workspace = if slot % 10 == 0 { "mine" } else { "other" };
                        let id = insert_embedded(conn, workspace, &vector);
                        index.insert(id, &vector);
                        if workspace == "mine" {
                            mine.push(id);
                        }
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(index.search(&[1.0, 0.0], 30, None).len(), index.len());

            let (hits, statements) = traced(&storage, |conn| {
                semantic_only_search_with_hnsw(
                    conn,
                    anonymous(&[1.0, 0.0]),
                    10,
                    0.0,
                    &SearchOptions {
                        workspace: Some("mine".to_string()),
                        ..Default::default()
                    },
                    &SearchConfig {
                        hnsw_enabled: true,
                        ..Default::default()
                    },
                    Some(&index),
                )
                .unwrap()
            });
            assert_eq!(ids_of(&hits), mine);
            assert_eq!(exact_scans(&statements), 0);
        }

        /// Every ANN round with candidates scores them in one such statement.
        fn ann_rounds(statements: &[String]) -> usize {
            statements
                .iter()
                .filter(|sql| sql.contains("current_vector") && sql.contains("m.id IN (?"))
                .count()
        }

        fn eligibility_probes(statements: &[String]) -> usize {
            statements
                .iter()
                .filter(|sql| sql.contains("SELECT COUNT(*)") && sql.contains("embeddings e"))
                .count()
        }

        fn hnsw_config() -> SearchConfig {
            SearchConfig {
                hnsw_enabled: true,
                ..Default::default()
            }
        }

        fn in_workspace(name: &str) -> SearchOptions {
            SearchOptions {
                workspace: Some(name.to_string()),
                ..Default::default()
            }
        }

        /// A sparse graph keeps large corpora fast; points on an arc need no more.
        fn sparse_index(metric: VectorMetric) -> HnswIndex<i64> {
            HnswIndex::new(HnswConfig {
                m: 8,
                m_max0: 16,
                ef_construction: 16,
                ..HnswConfig::new(2, metric)
            })
        }

        /// Embed one memory per slot along an arc, nearest to [1, 0] first.
        fn seed_arc(
            storage: &Storage,
            index: &mut HnswIndex<i64>,
            total: usize,
            workspace_of: impl Fn(usize) -> &'static str,
        ) -> Vec<MemoryId> {
            storage
                .with_transaction(|conn| {
                    Ok((0..total)
                        .map(|slot| {
                            let vector = unit_vector(3.0 * slot as f32 / total as f32);
                            let id = insert_embedded(conn, workspace_of(slot), &vector);
                            index.insert(id, &vector);
                            id
                        })
                        .collect())
                })
                .unwrap()
        }

        #[test]
        fn selective_workspace_goes_straight_to_the_exact_scan_and_broad_search_keeps_ann() {
            // 5000 vectors: 300 in "small", 450 in "medium" (just above the
            // fused window of 400), the rest in "large".
            let storage = Storage::open_in_memory().unwrap();
            let mut index = sparse_index(VectorMetric::Euclidean);
            seed_arc(&storage, &mut index, 5000, |slot| match slot % 100 {
                0..=5 => "small",
                10..=18 => "medium",
                _ => "large",
            });
            let query = [1.0, 0.0];
            let config = hnsw_config();
            let semantic = |options: &SearchOptions, depth: i64| {
                traced(&storage, |conn| {
                    semantic_only_search_with_hnsw(
                        conn,
                        anonymous(&query),
                        depth,
                        0.0,
                        options,
                        &config,
                        Some(&index),
                    )
                    .unwrap()
                })
            };
            let exact = |options: &SearchOptions, metric, depth: i64| {
                score_current_vectors(
                    &storage.connection(),
                    None,
                    (anonymous(&query), metric),
                    depth,
                    0.0,
                    options,
                    &config,
                )
                .unwrap()
            };

            for (workspace, eligible) in [("small", 300_usize), ("medium", 450)] {
                let options = in_workspace(workspace);
                // 200 is the semantic window, 400 the doubled hybrid one.
                for depth in [200_i64, 400] {
                    let (hits, statements) = semantic(&options, depth);
                    assert_eq!(hits.len(), eligible.min(depth as usize), "{workspace}");
                    assert_eq!(ann_rounds(&statements), 0, "{workspace}, {depth}");
                    assert_eq!(eligibility_probes(&statements), 1, "{workspace}, {depth}");
                    assert_eq!(exact_scans(&statements), 1, "{workspace}, {depth}");
                    // The direct path keeps the scale of the index.
                    let euclidean = exact(&options, VectorMetric::Euclidean, depth);
                    assert_eq!(as_json(&hits), as_json(&euclidean), "{workspace}, {depth}");
                    let cosine = exact(&options, VectorMetric::Cosine, depth);
                    assert_ne!(as_json(&hits), as_json(&cosine), "{workspace}, {depth}");
                }

                let hybrid_options = SearchOptions {
                    limit: Some(200),
                    min_score: Some(0.0),
                    strategy: Some(SearchStrategy::Hybrid),
                    ..in_workspace(workspace)
                };
                let (hits, statements) = traced(&storage, |conn| {
                    hybrid_search_with_hnsw(
                        conn,
                        "bulk memory",
                        Some(&query),
                        &hybrid_options,
                        &config,
                        Some(&index),
                    )
                    .unwrap()
                });
                assert_eq!(hits.len(), 200, "{workspace}");
                assert!(hits.iter().all(|hit| hit.memory.workspace == workspace));
                assert_eq!(ann_rounds(&statements), 0, "{workspace}");
                assert_eq!(exact_scans(&statements), 1, "{workspace}");
            }

            // Unfiltered and barely selective searches still finish in the graph.
            for options in [SearchOptions::default(), in_workspace("large")] {
                let (hits, statements) = semantic(&options, 400);
                assert_eq!(hits.len(), 400);
                assert_eq!(ann_rounds(&statements), 1);
                assert_eq!(exact_scans(&statements), 0);
            }
        }

        fn sampled_probes(statements: &[String]) -> usize {
            count_containing(statements, "json_each(?)")
        }

        #[test]
        fn low_fraction_above_the_first_round_skips_the_ann_rounds_it_would_discard() {
            // 16000 vectors, spread evenly: 8% "low", 40% "half", 52% "wide".
            let storage = Storage::open_in_memory().unwrap();
            let mut index = sparse_index(VectorMetric::Euclidean);
            let owner = |slot: usize| match slot % 100 {
                0..=7 => "low",
                8..=47 => "half",
                _ => "wide",
            };
            let ids = seed_arc(&storage, &mut index, 16_000, owner);
            let query = [1.0, 0.0];
            let config = hnsw_config();
            let semantic = |options: &SearchOptions, depth: usize| {
                traced(&storage, |conn| {
                    semantic_only_search_with_hnsw(
                        conn,
                        anonymous(&query),
                        depth as i64,
                        0.0,
                        options,
                        &config,
                        Some(&index),
                    )
                    .unwrap()
                })
            };
            let widest: Vec<MemoryId> = index
                .search(&query, HNSW_MAX_CANDIDATES, None)
                .iter()
                .map(|hit| hit.id)
                .collect();

            // "low" is settled by the bounded count. "half" fills that count, so
            // only the sample can tell that its fraction is too low for 2000.
            for (workspace, depth, samples) in [("low", 400, 0), ("half", 2000, 1)] {
                let owned: Vec<MemoryId> = ids
                    .iter()
                    .enumerate()
                    .filter(|(slot, _)| owner(*slot) == workspace)
                    .map(|(_, &id)| id)
                    .collect();
                assert!(
                    owned.len() > initial_candidate_k(depth),
                    "{workspace}: a count of the first round alone must not settle it"
                );
                let reachable = widest
                    .iter()
                    .filter(|id| owned.binary_search(id).is_ok())
                    .count();
                assert!(reachable < depth, "{workspace}: every round would be lost");

                let options = in_workspace(workspace);
                let (hits, statements) = semantic(&options, depth);
                assert_eq!(ann_rounds(&statements), 0, "{workspace}");
                assert_eq!(exact_scans(&statements), 1, "{workspace}");
                assert_eq!(eligibility_probes(&statements), 1, "{workspace}");
                assert_eq!(sampled_probes(&statements), samples, "{workspace}");
                assert_eq!(ids_of(&hits), owned[..depth], "{workspace}");
            }

            // A high fraction stays in the graph, whichever estimate settles it.
            for (options, depth, samples) in [
                (in_workspace("wide"), 400, 0),
                (SearchOptions::default(), 2000, 1),
            ] {
                let (hits, statements) = semantic(&options, depth);
                assert_eq!(hits.len(), depth);
                assert_eq!(ann_rounds(&statements), 1, "depth {depth}");
                assert_eq!(exact_scans(&statements), 0, "depth {depth}");
                assert_eq!(sampled_probes(&statements), samples, "depth {depth}");
            }
        }

        #[test]
        fn eligible_needed_scales_with_the_index_and_never_exceeds_it() {
            // 5000 eligible in 100000 cannot yield 400 from 4096 candidates.
            assert_eq!(eligible_needed(100_000, 400), 12_208);
            assert_eq!(eligible_needed(100_000, 10), 318);
            assert_eq!(eligible_needed(SELECTIVITY_SAMPLE, 400), 125);
            for wanted in [3500, HNSW_MAX_CANDIDATES] {
                assert_eq!(eligible_needed(100_000, wanted), 100_000);
            }
        }

        #[test]
        fn selectivity_sample_holds_distinct_indexed_ids_only() {
            let storage = Storage::open_in_memory().unwrap();
            let sample = |is_indexed: fn(&MemoryId) -> bool| {
                sample_indexed_ids(&storage.connection(), is_indexed).unwrap()
            };
            assert!(sample(|_| true).is_empty(), "an empty table has no sample");

            storage
                .with_transaction(|conn| {
                    for slot in 0..1000_usize {
                        insert_embedded(conn, "default", &unit_vector(slot as f32 * 0.001));
                    }
                    Ok(())
                })
                .unwrap();
            let even = sample(|id| id % 2 == 0);
            assert!(even.len() > 400, "the sample must cover the ID range");
            assert!(even.windows(2).all(|pair| pair[0] < pair[1]));
            assert!(even.iter().all(|id| (1..=1000).contains(id) && id % 2 == 0));
            assert!(sample(|_| false).is_empty());
        }

        #[test]
        fn eligibility_probe_counts_what_the_exact_scan_scores_for_every_filter() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| {
                    seed_corpus(conn);
                    // Never eligible, whatever the filters.
                    conn.execute(
                        "UPDATE memories SET expires_at = ?1 WHERE id % 13 = 0",
                        [TIMESTAMP],
                    )?;
                    conn.execute(
                        "UPDATE memories SET valid_to = ?1 WHERE id % 17 = 0",
                        [TIMESTAMP],
                    )?;
                    Ok(())
                })
                .unwrap();
            let conn = storage.connection();
            let values = [1.0, 0.1, 0.0];
            for (name, options) in filter_cases() {
                for model in [None, Some("default"), Some("absent")] {
                    let query = QueryVector {
                        values: &values,
                        model,
                    };
                    let hits = score_current_vectors(
                        &conn,
                        None,
                        (query, VectorMetric::Cosine),
                        1000,
                        f32::NEG_INFINITY,
                        &options,
                        &SearchConfig::default(),
                    )
                    .unwrap();
                    let scored = hits.len();
                    assert_eq!(scored == 0, model == Some("absent"), "{name}, {model:?}");
                    // The sampled count applies the same filters to its members only.
                    for step in [1, 2] {
                        let sample: Vec<MemoryId> =
                            (1..=60).filter(|id: &MemoryId| id % step == 0).collect();
                        let expected = ids_of(&hits).iter().filter(|id| *id % step == 0).count();
                        let counted =
                            count_eligible_in_sample(&conn, &sample, query, &options).unwrap();
                        assert_eq!(counted, expected, "{name}, {model:?}, step {step}");
                    }
                    for cap in [1, 3, 1000] {
                        let counted = count_eligible(&conn, query, &options, cap).unwrap();
                        assert_eq!(counted, scored.min(cap), "{name}, {model:?}, cap {cap}");
                    }
                }
                // Vectors of another dimension are not eligible either.
                let other_dimension = anonymous(&[1.0, 0.0]);
                let counted = count_eligible(&conn, other_dimension, &options, 1000).unwrap();
                assert_eq!(counted, 0, "{name}");
            }
        }

        #[test]
        fn eligibility_is_probed_only_when_the_answer_can_change_the_path() {
            let storage = Storage::open_in_memory().unwrap();
            let decide = |live, wanted| {
                traced(&storage, |conn| {
                    ann_is_worthwhile(
                        conn,
                        live,
                        wanted,
                        anonymous(&[1.0, 0.0]),
                        &SearchOptions::default(),
                        |_| true,
                    )
                    .unwrap()
                })
            };
            for (live, wanted, expected) in [
                (5000, 0, true),
                (30, 10, true),
                (HNSW_MAX_CANDIDATES, usize::MAX, true),
                (HNSW_MAX_CANDIDATES + 1, HNSW_MAX_CANDIDATES + 1, false),
            ] {
                let (worthwhile, statements) = decide(live, wanted);
                assert_eq!(worthwhile, expected, "live {live}, wanted {wanted}");
                assert!(statements.is_empty(), "live {live}, wanted {wanted}");
            }
            // One vector more than the first round examines: now it matters.
            let (worthwhile, statements) = decide(31, 10);
            assert!(!worthwhile, "the database holds no eligible memory");
            assert_eq!(eligibility_probes(&statements), 1);
        }

        #[test]
        fn ann_widens_when_enough_eligible_memories_sit_behind_foreign_ones() {
            let storage = Storage::open_in_memory().unwrap();
            let mut index = HnswIndex::new(HnswConfig::new(2, VectorMetric::Cosine));
            let ids = seed_arc(&storage, &mut index, 50, |slot| match slot {
                0..=29 => "other",
                _ => "mine",
            });
            let (hits, statements) = traced(&storage, |conn| {
                semantic_only_search_with_hnsw(
                    conn,
                    anonymous(&[1.0, 0.0]),
                    2,
                    -1.0,
                    &in_workspace("mine"),
                    &hnsw_config(),
                    Some(&index),
                )
                .unwrap()
            });
            assert_eq!(ids_of(&hits), ids[30..32]);
            assert_eq!(ann_rounds(&statements), 2);
            assert_eq!(exact_scans(&statements), 0);
        }

        #[test]
        fn ann_stopped_at_the_ceiling_still_falls_back_on_the_index_metric() {
            // Enough eligible memories to try the graph, but all except one sit
            // behind more foreign neighbours than the ceiling.
            let foreign = HNSW_MAX_CANDIDATES + 8;
            let is_mine = |slot: usize| slot == 0 || slot > foreign;
            let storage = Storage::open_in_memory().unwrap();
            let mut index = sparse_index(VectorMetric::Euclidean);
            let ids = seed_arc(&storage, &mut index, foreign + 21, |slot| {
                let owners = ["other", "mine"];
                owners[usize::from(is_mine(slot))]
            });
            let mine: Vec<MemoryId> = ids
                .iter()
                .enumerate()
                .filter(|(slot, _)| is_mine(*slot))
                .map(|(_, &id)| id)
                .collect();
            let query = [1.0, 0.0];
            let options = in_workspace("mine");
            let config = hnsw_config();
            let exact = score_current_vectors(
                &storage.connection(),
                None,
                (anonymous(&query), VectorMetric::Euclidean),
                5,
                0.0,
                &options,
                &config,
            )
            .unwrap();
            let (hits, statements) = traced(&storage, |conn| {
                semantic_only_search_with_hnsw(
                    conn,
                    anonymous(&query),
                    5,
                    0.0,
                    &options,
                    &config,
                    Some(&index),
                )
                .unwrap()
            });
            assert_eq!(ids_of(&hits), mine[..5]);
            assert_eq!(as_json(&hits), as_json(&exact));
            assert!(ann_rounds(&statements) > 1, "the graph must be tried first");
            assert_eq!(exact_scans(&statements), 1);
            assert_eq!(count_containing(&statements, "m.content"), 1);
        }

        #[test]
        fn min_score_rejecting_every_candidate_still_falls_back_to_the_exact_scan() {
            // The probe ignores `min_score`, so the graph is tried. It lags the
            // database: the only memory above the threshold is not indexed yet.
            let storage = Storage::open_in_memory().unwrap();
            let mut index = HnswIndex::new(HnswConfig::new(2, VectorMetric::Cosine));
            let unindexed = storage
                .with_transaction(|conn| {
                    for slot in 0..40_usize {
                        let vector = unit_vector(1.2 + slot as f32 * 0.005);
                        index.insert(insert_embedded(conn, "default", &vector), &vector);
                    }
                    Ok(insert_embedded(conn, "default", &[1.0, 0.0]))
                })
                .unwrap();
            let (hits, statements) = traced(&storage, |conn| {
                semantic_only_search_with_hnsw(
                    conn,
                    anonymous(&[1.0, 0.0]),
                    10,
                    0.9,
                    &SearchOptions::default(),
                    &hnsw_config(),
                    Some(&index),
                )
                .unwrap()
            });
            assert_eq!(ids_of(&hits), [unindexed]);
            assert_eq!(ann_rounds(&statements), 2);
            assert_eq!(exact_scans(&statements), 1);
        }

        #[test]
        fn client_limits_neither_overflow_nor_pass_the_candidate_ceiling() {
            assert_eq!(initial_candidate_k(0), 16);
            assert_eq!(initial_candidate_k(10), 30);
            assert_eq!(initial_candidate_k(5000), HNSW_MAX_CANDIDATES);
            assert_eq!(initial_candidate_k(usize::MAX), HNSW_MAX_CANDIDATES);
            assert_eq!(limit_as_count(-1), 0);

            let storage = Storage::open_in_memory().unwrap();
            let mut index = HnswIndex::new(HnswConfig::new(2, VectorMetric::Cosine));
            storage
                .with_transaction(|conn| {
                    for slot in 0..5_usize {
                        let vector = unit_vector(slot as f32 * 0.1);
                        index.insert(insert_embedded(conn, "default", &vector), &vector);
                    }
                    Ok(())
                })
                .unwrap();
            for hnsw_enabled in [false, true] {
                let config = SearchConfig {
                    hnsw_enabled,
                    ..Default::default()
                };
                for strategy in [
                    SearchStrategy::KeywordOnly,
                    SearchStrategy::SemanticOnly,
                    SearchStrategy::Hybrid,
                ] {
                    for (limit, expected) in [(0, 0), (i64::MAX, 5)] {
                        let options = SearchOptions {
                            limit: Some(limit),
                            strategy: Some(strategy),
                            ..Default::default()
                        };
                        let hits = storage
                            .with_connection(|conn| {
                                hybrid_search_with_hnsw(
                                    conn,
                                    "bulk memory",
                                    Some(&[1.0, 0.0]),
                                    &options,
                                    &config,
                                    Some(&index),
                                )
                            })
                            .unwrap();
                        assert_eq!(hits.len(), expected, "{strategy:?}, limit {limit}");
                    }
                }
            }
        }

        #[test]
        fn precomputed_query_norm_matches_naive_scan_on_edge_cases_and_all_metrics() {
            const DIM: usize = 9;
            let storage = Storage::open_in_memory().unwrap();
            let conn = storage.connection();

            let rows: [(MemoryId, [f32; DIM]); 9] = [
                (1, [1.0, 0.5, -0.25, 0.75, -0.5, 0.25, 0.5, -0.75, 0.125]),
                (2, [-0.5, 1.0, 0.25, -0.75, 0.5, -0.25, 0.125, 0.75, -0.5]),
                (3, [0.0; DIM]),
                (4, [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1e18, -1e-30]),
                (5, [1e-20; DIM]),
                (6, [f32::NAN; DIM]),
                (7, [f32::INFINITY; DIM]),
                (8, [f32::NEG_INFINITY; DIM]),
                (9, [1e30; DIM]),
            ];
            for (id, vector) in rows {
                insert_row(&conn, id, "default", TIMESTAMP, &vector);
            }
            conn.execute_batch(
                "UPDATE memories SET metadata = '{\"project_path\":\"/repo/a\"}' WHERE id = 1;
                 INSERT OR IGNORE INTO tags (name) VALUES ('project-context');
                 INSERT INTO memory_tags (memory_id, tag_id)
                 SELECT 1, id FROM tags WHERE name = 'project-context';",
            )
            .unwrap();

            let queries: [(&str, [f32; DIM]); 4] = [
                ("zero", [0.0; DIM]),
                (
                    "unit remainder",
                    [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
                ),
                ("mixed", [1.0, -0.5, 0.25, 0.75, -1.25, 0.1, -0.3, 0.9, 0.4]),
                ("overflow", [1e30; DIM]),
            ];
            let plain = SearchConfig::default();
            let boosted = SearchConfig {
                project_context_path: Some("/repo/a".to_string()),
                ..Default::default()
            };
            let options = SearchOptions::default();

            for (q_label, values) in queries {
                for metric in [
                    VectorMetric::Cosine,
                    VectorMetric::DotProduct,
                    VectorMetric::Euclidean,
                ] {
                    for (c_label, config) in [("plain", &plain), ("boosted", &boosted)] {
                        let query = (anonymous(&values), metric);
                        let actual =
                            production_scan(&conn, None, query, 20, -1.0, &options, config)
                                .unwrap();
                        let expected =
                            naive_scan(&conn, None, query, 20, -1.0, &options, config).unwrap();
                        let context = format!("{q_label}, {metric:?}, {c_label}");
                        assert_same(&actual, &expected, &context);

                        if q_label == "zero" && metric == VectorMetric::Cosine {
                            // Rows 6..=9 produce NaN via 0.0 * NaN or 0.0 * Inf and must be skipped.
                            assert_eq!(ids_of(&actual), [1, 2, 3, 4, 5], "{context}");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tied_scan;
