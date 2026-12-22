//! Search result reranking
//!
//! Provides post-search reranking to improve result quality through:
//! - Query-document relevance scoring
//! - Recency boosting
//! - Importance weighting
//! - Entity mention boosting
//! - Context-aware scoring
//!
//! Supports pluggable reranking strategies with a default heuristic-based
//! approach and optional integration with cross-encoder models.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::error::EngramError;
use crate::observability::redact::redacted;
use crate::types::{Memory, MemoryId, MemoryType, SearchResult};

/// Configuration for the reranker
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankConfig {
    /// Enable reranking
    pub enabled: bool,
    /// Reranking strategy to use
    pub strategy: RerankStrategy,
    /// Weight for original search score (0.0 - 1.0)
    pub original_score_weight: f32,
    /// Weight for rerank score (0.0 - 1.0)
    pub rerank_score_weight: f32,
    /// Boost for recent memories (per day, decays exponentially)
    pub recency_boost: f32,
    /// Half-life for recency boost in days
    pub recency_half_life_days: f32,
    /// Boost per importance point
    pub importance_boost: f32,
    /// Score value for memories linked to an entity mentioned in the query
    pub entity_linked_score: f32,
    /// Boost for exact phrase matches
    pub exact_match_boost: f32,
    /// Minimum number of results to consider for reranking
    pub min_results: usize,
    /// Maximum number of results to rerank (for performance); later results are
    /// kept after the reranked ones in their original order
    pub max_rerank_candidates: usize,
}

impl Default for RerankConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            strategy: RerankStrategy::Heuristic,
            original_score_weight: 0.6,
            rerank_score_weight: 0.4,
            recency_boost: 0.05,
            recency_half_life_days: 30.0,
            importance_boost: 0.1,
            entity_linked_score: 1.0,
            exact_match_boost: 0.2,
            min_results: 3,
            max_rerank_candidates: 100,
        }
    }
}

/// Reranking strategy
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RerankStrategy {
    /// No reranking, keep original order
    None,
    /// Heuristic-based reranking using query features
    #[default]
    Heuristic,
    /// Cross-encoder model (requires external API or local model)
    CrossEncoder,
    /// Reciprocal Rank Fusion with multiple signals
    MultiSignal,
}

/// Reranking result with explanation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankResult {
    /// Original search result
    pub result: SearchResult,
    /// Original rank (1-indexed)
    pub original_rank: usize,
    /// New rank after reranking (1-indexed)
    pub new_rank: usize,
    /// Rerank score details
    pub rerank_info: RerankInfo,
}

/// Detailed reranking information for explainability
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RerankInfo {
    /// Original search score
    pub original_score: f32,
    /// Final combined score
    pub final_score: f32,
    /// Rerank score before combination
    pub rerank_score: f32,
    /// Individual score components
    pub components: RerankComponents,
}

/// Individual components of the rerank score
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RerankComponents {
    /// Score from term overlap
    pub term_overlap: f32,
    /// Score from recency
    pub recency: f32,
    /// Score from memory importance
    pub importance: f32,
    /// Score from DB-level links to entities mentioned in the query
    pub entity_linked: f32,
    /// Score from exact phrase match
    pub exact_match: f32,
    /// Score from memory type relevance
    pub type_relevance: f32,
    /// Score from tag matches
    pub tag_match: f32,
}

/// Reranker for search results
pub struct Reranker {
    config: RerankConfig,
}

impl Reranker {
    /// Create a new reranker with default config
    pub fn new() -> Self {
        Self {
            config: RerankConfig::default(),
        }
    }

    /// Create a new reranker with custom config
    pub fn with_config(config: RerankConfig) -> Self {
        Self { config }
    }

    /// Rerank search results.
    ///
    /// Every input result is returned exactly once. Only the first
    /// `max_rerank_candidates` results are reordered; the rest follow in their
    /// original order, never scoring above the last reranked one.
    ///
    /// `conn` is optional; when provided, memories linked (`memory_entities`)
    /// to an entity that the query mentions by name or alias get an extra boost.
    pub fn rerank(
        &self,
        results: Vec<SearchResult>,
        query: &str,
        conn: Option<&rusqlite::Connection>,
    ) -> Vec<RerankResult> {
        if !self.config.enabled
            || results.len() < self.config.min_results
            || self.config.max_rerank_candidates == 0
        {
            // Return results unchanged but with rerank info
            return self.no_rerank(results);
        }

        match self.config.strategy {
            RerankStrategy::None => self.no_rerank(results),
            RerankStrategy::Heuristic => self.heuristic_rerank(results, query, conn),
            RerankStrategy::CrossEncoder => {
                // Cross-encoder requires external model, fallback to heuristic
                self.heuristic_rerank(results, query, conn)
            }
            RerankStrategy::MultiSignal => self.multi_signal_rerank(results, query, conn),
        }
    }

    /// No reranking - just wrap results
    fn no_rerank(&self, results: Vec<SearchResult>) -> Vec<RerankResult> {
        results
            .into_iter()
            .enumerate()
            .map(|(i, r)| RerankResult {
                rerank_info: RerankInfo {
                    original_score: r.score,
                    final_score: r.score,
                    rerank_score: 0.0,
                    components: RerankComponents::default(),
                },
                result: r,
                original_rank: i + 1,
                new_rank: i + 1,
            })
            .collect()
    }

    /// Heuristic-based reranking
    fn heuristic_rerank(
        &self,
        results: Vec<SearchResult>,
        query: &str,
        conn: Option<&rusqlite::Connection>,
    ) -> Vec<RerankResult> {
        let (mut window, tail) = self.split_window(results, query, conn);

        let original_scores: Vec<f32> = window
            .iter()
            .map(|r| r.rerank_info.original_score)
            .collect();
        for (item, normalized) in window.iter_mut().zip(normalize_scores(&original_scores)) {
            let info = &mut item.rerank_info;
            info.rerank_score = finite_or_zero(self.combine_components(&info.components));
            info.final_score = finite_or_zero(
                self.config.original_score_weight * normalized
                    + self.config.rerank_score_weight * info.rerank_score,
            );
        }

        finish_ranking(window, tail)
    }

    /// Split results into the rerank window, with score components computed,
    /// and the untouched tail. Per-item work is limited to the window.
    fn split_window(
        &self,
        mut results: Vec<SearchResult>,
        query: &str,
        conn: Option<&rusqlite::Connection>,
    ) -> (Vec<RerankResult>, Vec<SearchResult>) {
        let window_len = results.len().min(self.config.max_rerank_candidates);
        let tail = results.split_off(window_len);

        let query_terms = extract_terms(query);
        let query_lower = query.to_lowercase();
        let entity_linked = conn
            .map(|conn| memories_linked_to_query_entities(conn, &results, query))
            .unwrap_or_default();

        let window = results
            .into_iter()
            .enumerate()
            .map(|(i, r)| RerankResult {
                rerank_info: RerankInfo {
                    original_score: r.score,
                    components: self.compute_rerank_components(
                        &r.memory,
                        &query_terms,
                        &query_lower,
                        entity_linked.contains(&r.memory.id),
                    ),
                    ..Default::default()
                },
                result: r,
                original_rank: i + 1,
                new_rank: 0, // Set by `finish_ranking`
            })
            .collect();

        (window, tail)
    }

    /// Multi-signal reranking using RRF across multiple signals
    fn multi_signal_rerank(
        &self,
        results: Vec<SearchResult>,
        query: &str,
        conn: Option<&rusqlite::Connection>,
    ) -> Vec<RerankResult> {
        let (mut window, tail) = self.split_window(results, query, conn);

        // Compute multiple rankings
        let ranks_by = |signal: fn(&RerankInfo) -> f32| {
            let values: Vec<f32> = window.iter().map(|r| signal(&r.rerank_info)).collect();
            descending_ranks(&values)
        };
        let original_ranks = ranks_by(|info| info.original_score);
        let recency_ranks = ranks_by(|info| info.components.recency);
        let term_ranks = ranks_by(|info| info.components.term_overlap);

        // RRF fusion
        let k = 60.0;
        for (i, item) in window.iter_mut().enumerate() {
            let rrf_score = 1.0 / (k + original_ranks[i] as f32)
                + 0.5 / (k + recency_ranks[i] as f32)
                + 0.5 / (k + term_ranks[i] as f32);
            item.rerank_info.rerank_score = rrf_score;
            item.rerank_info.final_score = rrf_score;
        }

        finish_ranking(window, tail)
    }

    /// Compute reranking score components for a memory
    fn compute_rerank_components(
        &self,
        memory: &Memory,
        query_terms: &HashSet<String>,
        query_lower: &str,
        linked_to_query_entity: bool,
    ) -> RerankComponents {
        let content_lower = memory.content.to_lowercase();

        RerankComponents {
            term_overlap: compute_term_overlap(&memory.content, query_terms),
            recency: self.compute_recency_score(memory),
            importance: memory.importance * self.config.importance_boost,
            entity_linked: if linked_to_query_entity {
                self.config.entity_linked_score
            } else {
                0.0
            },
            exact_match: if content_lower.contains(query_lower) {
                self.config.exact_match_boost
            } else {
                0.0
            },
            type_relevance: self.compute_type_relevance(memory),
            tag_match: self.compute_tag_match_score(memory, query_terms),
        }
    }

    /// Combine component scores into a single rerank score
    fn combine_components(&self, components: &RerankComponents) -> f32 {
        // Weighted combination of components (weights sum to 1.0)
        components.term_overlap * 0.25
            + components.recency * 0.15
            + components.importance * 0.15
            + components.entity_linked * 0.20
            + components.exact_match * 0.15
            + components.type_relevance * 0.05
            + components.tag_match * 0.05
    }

    /// Compute recency score with exponential decay
    fn compute_recency_score(&self, memory: &Memory) -> f32 {
        let now = chrono::Utc::now();
        // A future timestamp counts as brand new instead of growing without bound
        let age_days = (now - memory.created_at).num_days().max(0) as f32;

        // Exponential decay: score = boost * 0.5^(age/half_life)
        let decay = 0.5_f32.powf(age_days / self.config.recency_half_life_days);
        finite_or_zero(self.config.recency_boost * decay)
    }

    /// Compute type relevance (some types are generally more relevant)
    fn compute_type_relevance(&self, memory: &Memory) -> f32 {
        match memory.memory_type {
            MemoryType::Decision => 0.1,
            MemoryType::Preference => 0.08,
            MemoryType::Learning => 0.06,
            MemoryType::Context => 0.05,
            MemoryType::Note => 0.04,
            MemoryType::Todo => 0.03,
            MemoryType::Issue => 0.03,
            MemoryType::Credential => 0.02,
            MemoryType::Custom => 0.04,
            MemoryType::TranscriptChunk => 0.02, // Lower relevance for transcript chunks
            MemoryType::Episodic => 0.07,
            MemoryType::Procedural => 0.06,
            MemoryType::Summary => 0.05,
            MemoryType::Checkpoint => 0.04,
            MemoryType::Image | MemoryType::Audio | MemoryType::Video => 0.05,
            MemoryType::Fact => 0.06,     // Facts have moderate relevance
            MemoryType::Verbatim => 0.05, // Verbatim documents/transcripts
        }
    }

    /// Compute tag match score
    fn compute_tag_match_score(&self, memory: &Memory, query_terms: &HashSet<String>) -> f32 {
        if memory.tags.is_empty() || query_terms.is_empty() {
            return 0.0;
        }

        let tag_set: HashSet<String> = memory.tags.iter().map(|t| t.to_lowercase()).collect();
        let matches = query_terms.intersection(&tag_set).count();

        if matches > 0 {
            0.1 * (matches as f32 / query_terms.len().min(memory.tags.len()) as f32)
        } else {
            0.0
        }
    }
}

impl Default for Reranker {
    fn default() -> Self {
        Self::new()
    }
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// Min-max normalize scores to `[0, 1]`, so the original score weighs the same
/// for RRF (at most ~0.016), BM25 (`[0.5, 1)`) and cosine scores.
///
/// Min-max was chosen over rank normalization because ties stay ties without a
/// special case, and relative gaps survive: ranks would invent equal gaps
/// between near-identical scores. In very small sets both spread the first and
/// last results fully apart, which only errs towards the original order. All
/// equal scores map to 1.0 (nothing to separate); non-finite scores map to 0.0.
fn normalize_scores(scores: &[f32]) -> Vec<f32> {
    let finite = || scores.iter().copied().filter(|score| score.is_finite());
    // f64: the range of two finite f32 values cannot overflow
    let min = f64::from(finite().fold(f32::INFINITY, f32::min));
    let range = f64::from(finite().fold(f32::NEG_INFINITY, f32::max)) - min;

    scores
        .iter()
        .map(|&score| {
            if !score.is_finite() {
                0.0
            } else if range > 0.0 {
                ((f64::from(score) - min) / range) as f32
            } else {
                1.0
            }
        })
        .collect()
}

/// 1-indexed rank of each value, highest first; ties keep the original order
/// and non-finite values come last.
fn descending_ranks(values: &[f32]) -> Vec<usize> {
    let key = |i: usize| {
        if values[i].is_finite() {
            values[i]
        } else {
            f32::NEG_INFINITY
        }
    };
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| {
        key(b)
            .partial_cmp(&key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.cmp(&b))
    });

    let mut ranks = vec![0; values.len()];
    for (position, index) in order.into_iter().enumerate() {
        ranks[index] = position + 1;
    }
    ranks
}

/// Sort the reranked window, append the tail in its original order and number
/// the final ranks.
///
/// Tail scores are still on the raw search scale (BM25 reaches ~1.0), so they
/// are capped to keep `final_score` non-increasing across the boundary.
fn finish_ranking(mut window: Vec<RerankResult>, tail: Vec<SearchResult>) -> Vec<RerankResult> {
    window.sort_by(|a, b| {
        b.rerank_info
            .final_score
            .partial_cmp(&a.rerank_info.final_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.original_rank.cmp(&b.original_rank))
    });

    let window_len = window.len();
    let mut ceiling = window.last().map_or(0.0, |r| r.rerank_info.final_score);
    window.extend(tail.into_iter().enumerate().map(|(i, r)| {
        if r.score.is_finite() {
            ceiling = ceiling.min(r.score);
        }
        RerankResult {
            rerank_info: RerankInfo {
                original_score: r.score,
                final_score: ceiling,
                ..Default::default()
            },
            result: r,
            original_rank: window_len + i + 1,
            new_rank: 0,
        }
    }));

    for (i, item) in window.iter_mut().enumerate() {
        item.new_rank = i + 1;
    }
    window
}

/// Memory IDs bound per entity lookup statement (bounds SQL variables).
const ENTITY_LOOKUP_BATCH: usize = 100;

/// IDs of the `window` memories linked to an entity that `query` mentions.
///
/// The boost is optional, so a failed lookup is logged and yields no boost
/// instead of failing the search.
fn memories_linked_to_query_entities(
    conn: &rusqlite::Connection,
    window: &[SearchResult],
    query: &str,
) -> HashSet<MemoryId> {
    let query_words = words(query);
    if query_words.is_empty() {
        return HashSet::new();
    }

    let memory_ids: Vec<MemoryId> = window.iter().map(|r| r.memory.id).collect();
    load_query_entity_links(conn, &memory_ids, &query_words).unwrap_or_else(|e| {
        let e = EngramError::from(e);
        tracing::warn!(
            error = %redacted(&e),
            candidates = memory_ids.len(),
            "Rerank entity lookup failed; continuing without entity boost"
        );
        HashSet::new()
    })
}

fn load_query_entity_links(
    conn: &rusqlite::Connection,
    memory_ids: &[MemoryId],
    query_words: &[String],
) -> rusqlite::Result<HashSet<MemoryId>> {
    let mut linked = HashSet::new();
    // Popular entities repeat across memories: match each one only once
    let mut mentioned_entities: HashMap<i64, bool> = HashMap::new();

    for batch in memory_ids.chunks(ENTITY_LOOKUP_BATCH) {
        let placeholders = vec!["?"; batch.len()].join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT me.memory_id, e.id, e.name, e.normalized_name, e.aliases
             FROM memory_entities me
             JOIN entities e ON e.id = me.entity_id
             WHERE me.memory_id IN ({placeholders})"
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(batch))?;
        while let Some(row) = rows.next()? {
            let entity_id: i64 = row.get(1)?;
            let mentioned = match mentioned_entities.get(&entity_id) {
                Some(&known) => known,
                None => {
                    let name: String = row.get(2)?;
                    let normalized_name: String = row.get(3)?;
                    let aliases: String = row.get(4)?;
                    let mentioned = mentions_phrase(query_words, &name)
                        || mentions_phrase(query_words, &normalized_name)
                        || parse_aliases(entity_id, &aliases)
                            .iter()
                            .any(|alias| mentions_phrase(query_words, alias));
                    mentioned_entities.insert(entity_id, mentioned);
                    mentioned
                }
            };
            if mentioned {
                linked.insert(row.get(0)?);
            }
        }
    }

    Ok(linked)
}

/// Parse the `entities.aliases` JSON array; a malformed value is logged.
fn parse_aliases(entity_id: i64, aliases: &str) -> Vec<String> {
    serde_json::from_str(aliases).unwrap_or_else(|e| {
        let e = EngramError::from(e);
        tracing::warn!(
            entity_id,
            error = %redacted(&e),
            "Ignoring malformed entity aliases while reranking"
        );
        Vec::new()
    })
}

/// Lowercased alphanumeric words in order, so `@alice` matches `Alice`.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether `phrase` occurs in the query as consecutive whole words.
fn mentions_phrase(query_words: &[String], phrase: &str) -> bool {
    let phrase_words = words(phrase);
    !phrase_words.is_empty()
        && query_words
            .windows(phrase_words.len())
            .any(|candidate| candidate == phrase_words.as_slice())
}

/// Extract normalized terms from text
fn extract_terms(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() > 2)
        .map(|s| s.to_string())
        .collect()
}

/// Compute term overlap score between content and query terms
fn compute_term_overlap(content: &str, query_terms: &HashSet<String>) -> f32 {
    if query_terms.is_empty() {
        return 0.0;
    }

    let content_terms = extract_terms(content);
    let matches = query_terms.intersection(&content_terms).count();

    matches as f32 / query_terms.len() as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MatchInfo, MemoryScope, SearchStrategy, Visibility};
    use chrono::Utc;
    use std::collections::HashMap;

    fn create_test_memory(content: &str, importance: f32) -> Memory {
        Memory {
            id: 1,
            content: content.to_string(),
            memory_type: MemoryType::Note,
            importance,
            tags: vec![],
            access_count: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            last_accessed_at: None,
            owner_id: None,
            visibility: Visibility::Private,
            version: 1,
            has_embedding: false,
            metadata: HashMap::new(),
            scope: MemoryScope::Global,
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
        }
    }

    fn create_test_result(memory: Memory, score: f32) -> SearchResult {
        SearchResult {
            memory,
            score,
            match_info: MatchInfo {
                strategy: SearchStrategy::Hybrid,
                matched_terms: vec![],
                highlights: vec![],
                semantic_score: None,
                keyword_score: Some(score),
            },
        }
    }

    #[test]
    fn test_reranker_preserves_order_when_disabled() {
        let config = RerankConfig {
            enabled: false,
            ..Default::default()
        };
        let reranker = Reranker::with_config(config);

        let results = vec![
            create_test_result(create_test_memory("First result", 0.5), 0.9),
            create_test_result(create_test_memory("Second result", 0.5), 0.8),
            create_test_result(create_test_memory("Third result", 0.5), 0.7),
        ];

        let reranked = reranker.rerank(results, "test query", None);

        assert_eq!(reranked[0].new_rank, 1);
        assert_eq!(reranked[1].new_rank, 2);
        assert_eq!(reranked[2].new_rank, 3);
    }

    #[test]
    fn test_exact_match_boost() {
        let reranker = Reranker::new();

        let results = vec![
            create_test_result(create_test_memory("Some unrelated content", 0.5), 0.9),
            create_test_result(
                create_test_memory("This contains test query exactly", 0.5),
                0.7,
            ),
            create_test_result(create_test_memory("Another unrelated text", 0.5), 0.8),
        ];

        let reranked = reranker.rerank(results, "test query", None);

        // The result with exact match should be boosted
        let exact_match_result = reranked
            .iter()
            .find(|r| r.result.memory.content.contains("test query"))
            .unwrap();
        assert!(exact_match_result.rerank_info.components.exact_match > 0.0);
    }

    #[test]
    fn test_importance_boost() {
        let config = RerankConfig {
            min_results: 2, // Allow testing with 2 results
            ..Default::default()
        };
        let reranker = Reranker::with_config(config);

        let mut low_importance = create_test_memory("Test content low", 0.2);
        let mut high_importance = create_test_memory("Test content high", 0.9);

        low_importance.id = 1;
        high_importance.id = 2;

        let results = vec![
            create_test_result(low_importance, 0.8),
            create_test_result(high_importance, 0.75),
        ];

        let reranked = reranker.rerank(results, "test", None);

        // High importance memory should have higher importance component
        let high_result = reranked.iter().find(|r| r.result.memory.id == 2).unwrap();
        let low_result = reranked.iter().find(|r| r.result.memory.id == 1).unwrap();

        assert!(
            high_result.rerank_info.components.importance
                > low_result.rerank_info.components.importance
        );
    }

    const REORDERING_STRATEGIES: [RerankStrategy; 3] = [
        RerankStrategy::Heuristic,
        RerankStrategy::CrossEncoder,
        RerankStrategy::MultiSignal,
    ];

    /// Results with IDs `1..=n` in order, sharing `content`.
    fn results_with_scores(content: &str, scores: &[f32]) -> Vec<SearchResult> {
        scores
            .iter()
            .enumerate()
            .map(|(i, &score)| {
                let mut memory = create_test_memory(content, 0.5);
                memory.id = i as i64 + 1;
                create_test_result(memory, score)
            })
            .collect()
    }

    /// Scores of results ranked equally by both lists in hybrid search (k = 60).
    fn rrf_scores(n: usize) -> Vec<f32> {
        (1..=n).map(|rank| 1.0 / (60.0 + rank as f32)).collect()
    }

    /// Entity tables with one entity per `(memory_id, name, aliases_json)` link.
    fn entity_connection(links: &[(i64, &str, &str)]) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE entities (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                normalized_name TEXT NOT NULL,
                aliases TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE memory_entities (
                memory_id INTEGER NOT NULL,
                entity_id INTEGER NOT NULL,
                PRIMARY KEY (memory_id, entity_id)
            );",
        )
        .unwrap();
        for (i, (memory_id, name, aliases)) in links.iter().enumerate() {
            let entity_id = i as i64 + 1;
            conn.execute(
                "INSERT INTO entities (id, name, normalized_name, aliases)
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![entity_id, name, name.to_lowercase(), aliases],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO memory_entities (memory_id, entity_id) VALUES (?1, ?2)",
                rusqlite::params![memory_id, entity_id],
            )
            .unwrap();
        }
        conn
    }

    fn ids(reranked: &[RerankResult]) -> Vec<i64> {
        reranked.iter().map(|r| r.result.memory.id).collect()
    }

    /// IDs that received the entity boost, in ascending order.
    fn boosted_ids(reranked: &[RerankResult]) -> Vec<i64> {
        let mut boosted: Vec<i64> = reranked
            .iter()
            .filter(|r| r.rerank_info.components.entity_linked > 0.0)
            .map(|r| r.result.memory.id)
            .collect();
        boosted.sort_unstable();
        boosted
    }

    /// What the search handler relies on: every ID `1..=n` once, sequential
    /// ranks, finite and non-increasing final scores.
    #[track_caller]
    fn assert_rerank_contract(reranked: &[RerankResult], n: usize) {
        let mut sorted_ids = ids(reranked);
        sorted_ids.sort_unstable();
        assert_eq!(sorted_ids, (1..=n as i64).collect::<Vec<_>>());
        for (i, item) in reranked.iter().enumerate() {
            assert_eq!(item.new_rank, i + 1);
            assert_eq!(item.original_rank as i64, item.result.memory.id);
            assert!(item.rerank_info.final_score.is_finite());
        }
        for pair in reranked.windows(2) {
            assert!(
                pair[0].rerank_info.final_score >= pair[1].rerank_info.final_score,
                "final_score increases at rank {}",
                pair[1].new_rank
            );
        }
    }

    #[test]
    fn unrelated_entity_link_does_not_reorder_rrf_results() {
        let conn = entity_connection(&[(10, "Globex", "[]")]);
        let results = results_with_scores("Shared neutral content", &rrf_scores(10));

        let reranked = Reranker::new().rerank(results, "release checklist", Some(&conn));

        assert_rerank_contract(&reranked, 10);
        assert_eq!(ids(&reranked), (1..=10).collect::<Vec<i64>>());
        assert!(boosted_ids(&reranked).is_empty());
    }

    #[test]
    fn mentioned_entity_boosts_rrf_results() {
        let conn = entity_connection(&[(7, "Globex", "[]")]);
        let results = results_with_scores("Shared neutral content", &rrf_scores(10));

        let reranked = Reranker::new().rerank(results, "globex checklist", Some(&conn));

        assert_rerank_contract(&reranked, 10);
        assert_eq!(boosted_ids(&reranked), vec![7]);
        let boosted = reranked.iter().find(|r| r.result.memory.id == 7).unwrap();
        assert!(boosted.new_rank < boosted.original_rank);
    }

    #[test]
    fn entity_matching_uses_whole_names_and_aliases() {
        let conn = entity_connection(&[
            (1, "Priya Raman", "[]"),
            (2, "@alice", "[]"),
            (3, "Kubernetes", r#"["K8s"]"#),
            (4, "Meta", "[]"),
            (5, "---", "[]"),
            (6, "Broken", "not json"),
        ]);
        let boosted = |query: &str| {
            let results = results_with_scores("Shared neutral content", &rrf_scores(6));
            boosted_ids(&Reranker::new().rerank(results, query, Some(&conn)))
        };

        assert_eq!(boosted("what does PRIYA RAMAN own?"), vec![1]);
        assert_eq!(boosted("raman priya"), Vec::<i64>::new());
        assert_eq!(boosted("alice's tasks"), vec![2]);
        assert_eq!(boosted("k8s upgrade"), vec![3]);
        assert_eq!(boosted("metadata schema"), Vec::<i64>::new());
        assert_eq!(boosted("broken build at Meta"), vec![4, 6]);
        assert_eq!(boosted("--- ?"), Vec::<i64>::new());
    }

    #[test]
    fn entity_boost_works_on_the_real_schema() {
        use crate::intelligence::{EntityRelation, EntityType, ExtractedEntity};
        use crate::storage::queries::create_memory;
        use crate::storage::{link_entity_to_memory, upsert_entity, Storage};
        use crate::types::CreateMemoryInput;

        let storage = Storage::open_in_memory().unwrap();
        let reranked = storage
            .with_transaction(|conn| {
                let mut results = Vec::new();
                for (i, score) in rrf_scores(3).into_iter().enumerate() {
                    let input = CreateMemoryInput {
                        content: format!("Neutral note number {i}"),
                        ..Default::default()
                    };
                    results.push(create_test_result(create_memory(conn, &input)?, score));
                }
                let entity_id = upsert_entity(
                    conn,
                    &ExtractedEntity {
                        text: "Anthropic".to_string(),
                        normalized: "anthropic".to_string(),
                        entity_type: EntityType::Organization,
                        confidence: 0.9,
                        offset: 0,
                        length: 9,
                        suggested_relation: EntityRelation::Mentions,
                    },
                )?;
                let linked_id = results[1].memory.id;
                link_entity_to_memory(
                    conn,
                    linked_id,
                    entity_id,
                    EntityRelation::Mentions,
                    0.9,
                    None,
                )?;
                let reranked = Reranker::new().rerank(results, "anthropic roadmap", Some(conn));
                assert_eq!(boosted_ids(&reranked), vec![linked_id]);
                Ok(reranked)
            })
            .unwrap();
        assert_eq!(reranked.len(), 3);
    }

    #[test]
    fn entity_lookup_covers_windows_larger_than_one_batch() {
        let conn = entity_connection(&[(240, "Globex", "[]"), (260, "Globex", "[]")]);
        let reranker = Reranker::with_config(RerankConfig {
            max_rerank_candidates: 250,
            ..Default::default()
        });
        let results = results_with_scores("Shared neutral content", &rrf_scores(260));

        let reranked = reranker.rerank(results, "globex", Some(&conn));

        assert_rerank_contract(&reranked, 260);
        // 260 is in the tail, which is not scored
        assert_eq!(boosted_ids(&reranked), vec![240]);
    }

    #[test]
    fn failed_entity_lookup_is_logged_and_keeps_results() {
        use crate::observability::test_capture::{assert_logs_exclude, captured, install};

        install();
        let conn = rusqlite::Connection::open_in_memory().unwrap(); // no entity tables
        let results = results_with_scores("Shared neutral content", &rrf_scores(5));

        let reranked = Reranker::new().rerank(results, "rerank-sentinel-4417", Some(&conn));

        assert_rerank_contract(&reranked, 5);
        assert!(boosted_ids(&reranked).is_empty());
        assert!(captured().contains("Rerank entity lookup failed"));
        assert_logs_exclude(&["rerank-sentinel-4417"]);
    }

    #[test]
    fn results_beyond_the_window_are_kept_in_original_order() {
        let bm25_scores: Vec<f32> = (0..130).map(|i| 0.99 - 0.003 * i as f32).collect();
        for strategy in REORDERING_STRATEGIES {
            for scores in [bm25_scores.clone(), rrf_scores(130)] {
                let mut results = results_with_scores("Shared neutral content", &scores);
                // Strong matches inside the window and in the tail
                for result in results.iter_mut().filter(|r| r.memory.id % 7 == 0) {
                    result.memory.content = "The release checklist".to_string();
                }
                let reranker = Reranker::with_config(RerankConfig {
                    strategy,
                    ..Default::default()
                });

                let reranked = reranker.rerank(results.clone(), "release checklist", None);

                assert_rerank_contract(&reranked, 130);
                let order = ids(&reranked);
                assert_eq!(order[100..], (101..=130).collect::<Vec<i64>>()[..]);
                assert_ne!(order[..100], (1..=100).collect::<Vec<i64>>()[..]);
                for item in &reranked {
                    let input_score = scores[item.original_rank - 1];
                    assert_eq!(item.rerank_info.original_score, input_score);
                }
                let again = reranker.rerank(results, "release checklist", None);
                assert_eq!(order, ids(&again), "{strategy:?} is not deterministic");
            }
        }
    }

    #[test]
    fn small_sets_and_equal_scores_keep_the_original_order() {
        for strategy in REORDERING_STRATEGIES {
            let reranker = Reranker::with_config(RerankConfig {
                strategy,
                min_results: 0,
                ..Default::default()
            });
            for n in [0, 1, 2, 3, 20] {
                for score in [0.0, 0.0164, 0.8] {
                    let results = results_with_scores("Shared neutral content", &vec![score; n]);
                    let reranked = reranker.rerank(results, "release checklist", None);
                    assert_rerank_contract(&reranked, n);
                    assert_eq!(ids(&reranked), (1..=n as i64).collect::<Vec<_>>());
                }
            }
        }
    }

    #[test]
    fn non_finite_inputs_never_reach_final_scores() {
        for strategy in REORDERING_STRATEGIES {
            let reranker = Reranker::with_config(RerankConfig {
                strategy,
                recency_half_life_days: 0.0,
                max_rerank_candidates: 4,
                ..Default::default()
            });
            let scores = [f32::NAN, f32::INFINITY, 0.5, 0.4, f32::NAN, f32::INFINITY];
            let results = results_with_scores("Shared neutral content", &scores);

            let reranked = reranker.rerank(results, "release checklist", None);

            assert_rerank_contract(&reranked, scores.len());
        }
    }

    #[test]
    fn unranked_modes_keep_raw_scores_and_order() {
        let configs = [
            RerankConfig {
                enabled: false,
                ..Default::default()
            },
            RerankConfig {
                strategy: RerankStrategy::None,
                ..Default::default()
            },
            RerankConfig {
                min_results: 6,
                ..Default::default()
            },
            RerankConfig {
                max_rerank_candidates: 0,
                ..Default::default()
            },
        ];
        for config in configs {
            let scores = rrf_scores(5);
            let results = results_with_scores("Shared neutral content", &scores);
            let reranked = Reranker::with_config(config).rerank(results, "query", None);
            assert_rerank_contract(&reranked, 5);
            for (item, raw_score) in reranked.iter().zip(scores) {
                assert_eq!(item.rerank_info.final_score, raw_score);
            }
        }
    }

    #[test]
    fn normalize_scores_handles_gaps_ties_and_non_finite_values() {
        assert!(normalize_scores(&[]).is_empty());
        assert_eq!(normalize_scores(&[0.3]), vec![1.0]);
        assert_eq!(normalize_scores(&[0.0, 0.0]), vec![1.0, 1.0]);
        let tied = normalize_scores(&[1.0, 0.75, 0.75, 0.5]);
        assert_eq!(tied, vec![1.0, 0.5, 0.5, 0.0]);
        let non_finite = normalize_scores(&[f32::NAN, 1.0, 0.0]);
        assert_eq!(non_finite, vec![0.0, 1.0, 0.0]);
        assert_eq!(normalize_scores(&[f32::MAX, f32::MIN]), vec![1.0, 0.0]);
    }

    #[test]
    fn test_entity_linked_boost() {
        let conn = entity_connection(&[(1, "Entity", "[]")]);

        let config = RerankConfig {
            min_results: 2,
            ..Default::default()
        };
        let reranker = Reranker::with_config(config);

        let mut linked_memory = create_test_memory("Memory linked to an entity", 0.5);
        linked_memory.id = 1; // linked to the entity named in the query

        let mut unlinked_memory = create_test_memory("Memory with no entity link", 0.5);
        unlinked_memory.id = 2; // no row in memory_entities

        let results = vec![
            create_test_result(linked_memory, 0.8),
            create_test_result(unlinked_memory, 0.8), // same base score
        ];

        let reranked = reranker.rerank(results, "entity", Some(&conn));

        let linked_result = reranked.iter().find(|r| r.result.memory.id == 1).unwrap();
        let unlinked_result = reranked.iter().find(|r| r.result.memory.id == 2).unwrap();

        // Linked memory should have entity_linked component > 0
        assert!(
            linked_result.rerank_info.components.entity_linked > 0.0,
            "entity_linked should be non-zero for the linked memory"
        );
        // Unlinked memory should have entity_linked == 0
        assert_eq!(
            unlinked_result.rerank_info.components.entity_linked, 0.0,
            "entity_linked should be 0.0 for unlinked memory"
        );
        // Linked memory should rank first (higher final score)
        assert!(
            linked_result.rerank_info.final_score > unlinked_result.rerank_info.final_score,
            "entity-linked memory should score higher"
        );
    }

    #[test]
    fn test_term_overlap() {
        let terms: HashSet<String> = ["rust", "programming", "memory"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        let high_overlap = compute_term_overlap("Rust programming with memory management", &terms);
        let low_overlap = compute_term_overlap("Python web development", &terms);

        assert!(high_overlap > low_overlap);
        assert!(high_overlap > 0.5); // At least 2 of 3 terms match
    }

    #[test]
    fn test_multi_signal_rerank() {
        let config = RerankConfig {
            strategy: RerankStrategy::MultiSignal,
            ..Default::default()
        };
        let reranker = Reranker::with_config(config);

        let results = vec![
            create_test_result(create_test_memory("First memory", 0.5), 0.9),
            create_test_result(create_test_memory("Second memory", 0.5), 0.8),
            create_test_result(
                create_test_memory("Third memory with exact query", 0.5),
                0.7,
            ),
        ];

        let reranked = reranker.rerank(results, "exact query", None);

        // Results should be reranked
        assert_eq!(reranked.len(), 3);
        // All should have rerank info
        for r in &reranked {
            assert!(r.rerank_info.final_score > 0.0);
        }
    }
}
