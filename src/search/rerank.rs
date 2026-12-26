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
    /// Minimum number of results to reorder; smaller sets keep their order but
    /// are still scored on the scale of the active strategy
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
    /// Final combined score. Sets below `min_results` are not reordered, so
    /// there it is capped at the final score of the preceding result
    pub final_score: f32,
    /// Rerank score before combination (0.0 beyond `max_rerank_candidates`)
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
    /// Sets with fewer than `min_results` results keep their order, but are scored
    /// on the same scale as larger sets. Heuristic scores are relative to the best
    /// search score of the set: near-equal search scores stay close whatever the
    /// result count, but the best result scores high even if it is a weak match.
    /// Raw search scores are returned only when reranking is off:
    /// `enabled: false`, `RerankStrategy::None` or no candidates allowed.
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
            || self.config.strategy == RerankStrategy::None
            || self.config.max_rerank_candidates == 0
        {
            // Return results unchanged but with rerank info
            return self.no_rerank(results);
        }

        let reorder = results.len() >= self.config.min_results;
        let (mut window, tail) = self.split_window(results, query, conn);
        if self.config.strategy == RerankStrategy::MultiSignal {
            score_multi_signal(&mut window);
        } else {
            // Cross-encoder requires external model, fallback to heuristic
            self.score_heuristic(&mut window);
        }
        finish_ranking(window, tail, reorder)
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

    /// Heuristic scores: normalized original score plus weighted components
    fn score_heuristic(&self, window: &mut [RerankResult]) {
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

/// Multi-signal scores: RRF across the original, recency and term rankings
fn score_multi_signal(window: &mut [RerankResult]) {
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
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// Normalize scores to `[0, 1]` as `score / max`, so the best result gets the
/// full original weight for RRF (at most ~0.016), BM25 (`[0.5, 1)`) and cosine
/// scores alike.
///
/// Ratios survive: 0.0164 and 0.0161 become 1.0 and ~0.98 in a set of any size.
/// Min-max would spread them to 1.0 and 0.0, and ranks would invent equal gaps.
///
/// Negative scores (cosine or dot product with a negative `min_score`) have no
/// meaningful ratio to the maximum. If there are any, the lowest one becomes the
/// zero point, which keeps the order and the bounds. All equal scores, zeros
/// included, map to 1.0 (nothing to separate); non-finite scores map to 0.0.
fn normalize_scores(scores: &[f32]) -> Vec<f32> {
    let finite = || scores.iter().copied().filter(|score| score.is_finite());
    // f64: the range of two finite f32 values cannot overflow
    let bottom = f64::from(finite().fold(0.0, f32::min));
    let range = f64::from(finite().fold(f32::NEG_INFINITY, f32::max)) - bottom;

    scores
        .iter()
        .map(|&score| {
            if !score.is_finite() {
                0.0
            } else if range > 0.0 {
                ((f64::from(score) - bottom) / range) as f32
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

/// Order the scored window, append the tail in its original order and number
/// the final ranks. `final_score` never increases along the returned list.
///
/// Without `reorder` the window keeps its order, and a result that outscores its
/// predecessor is capped to it. The two then tie: the search ranked one first and
/// the other signals favor the other. Callers that sort again must sort stably.
fn finish_ranking(
    mut window: Vec<RerankResult>,
    tail: Vec<SearchResult>,
    reorder: bool,
) -> Vec<RerankResult> {
    if reorder {
        window.sort_by(|a, b| {
            b.rerank_info
                .final_score
                .partial_cmp(&a.rerank_info.final_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.original_rank.cmp(&b.original_rank))
        });
    } else {
        let mut ceiling = f32::INFINITY;
        for item in &mut window {
            ceiling = ceiling.min(item.rerank_info.final_score);
            item.rerank_info.final_score = ceiling;
        }
    }

    let last_final = window.last().map_or(0.0, |r| r.rerank_info.final_score);
    let window_min = window
        .iter()
        .map(|r| r.rerank_info.original_score)
        .filter(|score| score.is_finite())
        .reduce(f32::min)
        .unwrap_or(f32::NEG_INFINITY);
    let raw_scores: Vec<f32> = tail.iter().map(|r| r.score).collect();
    let final_scores = scale_tail_scores(last_final, window_min, &raw_scores);

    for (r, final_score) in tail.into_iter().zip(final_scores) {
        window.push(RerankResult {
            rerank_info: RerankInfo {
                original_score: r.score,
                final_score,
                ..Default::default()
            },
            result: r,
            original_rank: window.len() + 1,
            new_rank: 0,
        });
    }

    for (i, item) in window.iter_mut().enumerate() {
        item.new_rank = i + 1;
    }
    window
}

/// Map raw tail scores below `last_final`, the last reranked final score.
///
/// Raw scores are on another scale (BM25 reaches ~1.0). Capping them would tie
/// the whole tail and let `policy_rerank` shuffle it, so they are rescaled:
/// `last_final * raw / window_min`, where `window_min` is the lowest raw score
/// in the window. Ratios and order survive, and only equal raw scores tie
/// (besides neighbors closer than `f32` can represent after scaling).
///
/// The general form is `last_final - span * (1 - position)`, with `position` in
/// `[0, 1]` between the lowest score (or 0.0, if none is negative) and
/// `window_min`. Negative scores thus keep their relative gaps instead of
/// ratios, and `span` is 1.0 when a `last_final <= 0` leaves no room above zero.
/// A non-finite score, or one above its predecessor, gets the predecessor's.
fn scale_tail_scores(last_final: f32, window_min: f32, raw_scores: &[f32]) -> Vec<f32> {
    let finite = || raw_scores.iter().copied().filter(|score| score.is_finite());
    // Above `window_min` only if the input was not sorted
    let top = f64::from(finite().fold(window_min, f32::max));
    let bottom = f64::from(finite().fold(0.0, f32::min));
    let range = top - bottom;
    let last = f64::from(last_final);
    let span = if last > 0.0 { last } else { 1.0 };

    let mut ceiling = last_final;
    raw_scores
        .iter()
        .map(|&score| {
            // An empty range means that all scores are equal: nothing to separate
            if score.is_finite() && range > 0.0 {
                let position = (f64::from(score) - bottom) / range;
                ceiling = ceiling.min((last - span * (1.0 - position)) as f32);
            }
            ceiling
        })
        .collect()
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
    query_words: &[Word],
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

/// A word of a query or entity name, as compared by [`mentions_phrase`].
struct Word {
    text: String,
    /// Single character cut from longer unspaced text, like `見` in `見る`. Not
    /// equal to the same character standing alone, so an entity named `見` is
    /// matched only when the query separates it.
    cut_character: bool,
}

/// Query word whose leading dot is never optional. `.net` with an entity `net`
/// has the same form as `.env` with an entity `env`, so only the word itself
/// tells the product name from a path.
const DOTTED_NAME: &str = ".net";

impl Word {
    /// Whether this query word mentions `name`, a word of an entity name. The
    /// leading dot of a path is optional, so `.github` mentions `GitHub`. A dot
    /// in the name is not: `net` does not mention `.NET`. Nor does `.net` mention
    /// `net`, see [`DOTTED_NAME`].
    fn mentions(&self, name: &Word) -> bool {
        self.cut_character == name.cut_character
            && (self.text == name.text
                || (self.text != DOTTED_NAME
                    && self.text.strip_prefix('.') == Some(name.text.as_str())))
    }
}

/// Scripts written without spaces between words.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UnspacedScript {
    Han,
    Hiragana,
    Katakana,
}

/// `None` for every script that is matched by spaced words. That includes
/// Hangul: Korean separates words, although particles stay attached to them.
fn unspaced_script(c: char) -> Option<UnspacedScript> {
    match c {
        '\u{3005}'..='\u{3007}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{20000}'..='\u{3FFFF}' => Some(UnspacedScript::Han),
        '\u{3041}'..='\u{309F}' => Some(UnspacedScript::Hiragana),
        '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9F}' => {
            Some(UnspacedScript::Katakana)
        }
        _ => None,
    }
}

/// Lowercased alphanumeric words in order, so `@alice` matches `Alice`.
///
/// Symbols that distinguish names stay in the word: a trailing `++` (`C++`), a
/// trailing `#` not followed by a spaced-script word (`C#`, unlike `PR#294`) and
/// a dot that starts a word (`.NET`, unlike `node.js`, `end.Next` or `...and`).
/// A single `+` always separates, so `Disney+` is still found by `disney`.
///
/// Han, Hiragana and Katakana text is also split where the script changes, which
/// finds `東京` in `東京の予定` without a dictionary. Comparing whole runs instead
/// of substrings keeps `京都` out of `東京都` and `メタ` out of `メタデータ`. Known
/// limit: names inside a longer run of one script are missed, as in `東京出張` and
/// in most Chinese sentences, unless the query separates them.
fn words(text: &str) -> Vec<Word> {
    let chars: Vec<char> = text.to_lowercase().chars().collect();
    let in_word = |i: usize| chars.get(i).is_some_and(|c| c.is_alphanumeric());
    let in_spaced_word = |i: usize| in_word(i) && unspaced_script(chars[i]).is_none();

    let mut words = Vec::new();
    let mut end = 0;
    while end < chars.len() {
        if !in_word(end) {
            end += 1;
            continue;
        }
        let mut start = end;
        let script = unspaced_script(chars[start]);
        while in_word(end) && unspaced_script(chars[end]) == script {
            end += 1;
        }

        let mut cut_character = false;
        if script.is_some() {
            let attached = (start > 0 && in_word(start - 1)) || in_word(end);
            cut_character = end - start == 1 && attached;
        } else {
            let leading_dot = start > 0
                && chars[start - 1] == '.'
                && chars[start].is_alphabetic()
                && (start == 1 || !(in_spaced_word(start - 2) || chars[start - 2] == '.'));
            if leading_dot {
                start -= 1;
            }
            if chars[end..].starts_with(&['+', '+']) {
                end += 2;
            } else if chars.get(end) == Some(&'#') && !in_spaced_word(end + 1) {
                end += 1;
            }
        }
        words.push(Word {
            text: chars[start..end].iter().collect(),
            cut_character,
        });
    }
    words
}

/// Whether `phrase` occurs in the query as consecutive whole words, compared by
/// [`Word::mentions`].
fn mentions_phrase(query_words: &[Word], phrase: &str) -> bool {
    let phrase_words = words(phrase);
    !phrase_words.is_empty()
        && query_words.windows(phrase_words.len()).any(|candidate| {
            candidate
                .iter()
                .zip(&phrase_words)
                .all(|(word, name)| word.mentions(name))
        })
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
            (7, "C++", "[]"),
            (8, "C#", "[]"),
            (9, ".NET", "[]"),
            (10, "Node.js", "[]"),
            (11, "Visual Cpp", r#"["C++"]"#),
            (12, "東京", "[]"),
            (13, "京", "[]"),
            (14, "京都", "[]"),
            (15, "メタ", "[]"),
            (16, "GitHub", "[]"),
            (17, "env", "[]"),
            (18, "GitHub Actions", "[]"),
        ]);
        let boosted = |query: &str| {
            let results = results_with_scores("Shared neutral content", &rrf_scores(18));
            boosted_ids(&Reranker::new().rerank(results, query, Some(&conn)))
        };

        assert_eq!(boosted("what does PRIYA RAMAN own?"), vec![1]);
        assert_eq!(boosted("raman priya"), Vec::<i64>::new());
        assert_eq!(boosted("alice's tasks"), vec![2]);
        assert_eq!(boosted("k8s upgrade"), vec![3]);
        assert_eq!(boosted("metadata schema"), Vec::<i64>::new());
        assert_eq!(boosted("broken build at Meta"), vec![4, 6]);
        assert_eq!(boosted("--- ?"), Vec::<i64>::new());

        // Symbols that are part of a name, by name and by alias
        assert_eq!(boosted("usamos C++."), vec![7, 11]);
        assert_eq!(boosted("c++17 modules"), vec![7, 11]);
        assert_eq!(boosted("port it (C#)"), vec![8]);
        assert_eq!(boosted("C#の設定"), vec![8]);
        assert_eq!(boosted("vitamina c"), Vec::<i64>::new());
        assert_eq!(boosted("upgrade to .net 9"), vec![9]);
        assert_eq!(boosted("net revenue report"), Vec::<i64>::new());
        assert_eq!(boosted("fim. NET"), Vec::<i64>::new());
        assert_eq!(boosted("node.js setup"), vec![10]);

        // The leading dot of a path is optional, unless the name has it (`.NET`)
        assert_eq!(boosted(".github/workflows"), vec![16]);
        assert_eq!(boosted("edit repo/.github/workflows"), vec![16]);
        assert_eq!(boosted("where is .env"), vec![17]);
        assert_eq!(boosted("copy .env.local"), vec![17]);
        assert_eq!(boosted(".github/actions"), vec![16, 18]);
        assert_eq!(boosted("github env"), vec![16, 17]);
        assert_eq!(
            boosted(".environment .githubusercontent"),
            Vec::<i64>::new()
        );

        // Unspaced scripts: whole runs of one script, never substrings
        assert_eq!(boosted("東京の予定"), vec![12]);
        assert_eq!(boosted("東京都の予算"), Vec::<i64>::new());
        assert_eq!(boosted("京都 予定"), vec![14]);
        assert_eq!(boosted("メタの採用"), vec![15]);
        assert_eq!(boosted("メタデータの設計"), Vec::<i64>::new());
        // A one-character name needs explicit separation
        assert_eq!(boosted("京 予定"), vec![13]);
        assert_eq!(boosted("京の予定"), Vec::<i64>::new());
        // Known limit: no word segmentation inside a run
        assert_eq!(boosted("東京出張"), Vec::<i64>::new());
    }

    /// Rerank `n` results that differ only in search rank and entity links.
    fn rerank_neutral(conn: &rusqlite::Connection, n: usize, query: &str) -> Vec<RerankResult> {
        let results = results_with_scores("Shared neutral content", &rrf_scores(n));
        let reranked = Reranker::new().rerank(results, query, Some(conn));
        assert_rerank_contract(&reranked, n);
        reranked
    }

    #[test]
    fn dotted_net_and_net_are_distinct_in_both_directions() {
        // Memory 1 has no entity
        let conn = entity_connection(&[(2, "net", "[]"), (3, ".NET", "[]")]);

        for query in [
            ".net",
            "upgrade to .net 9",
            "migrar para .NET.",
            "port it (.NET)",
            "o runtime \".NET\"",
            "o runtime “.NET”",
            ".NET, depois Java",
            "C#/.NET",
            "talvez .NET...",
        ] {
            let reranked = rerank_neutral(&conn, 3, query);
            assert_eq!(boosted_ids(&reranked), vec![3], "{query}");
            assert_eq!(ids(&reranked), vec![3, 1, 2], "{query}");
        }

        for query in [
            "net",
            "net revenue report",
            "gross or net.",
            "revenue (net)",
            "the \"net\" value",
            "net, not gross",
            "fim. NET",
            "...net",
            "net...",
        ] {
            let reranked = rerank_neutral(&conn, 3, query);
            assert_eq!(boosted_ids(&reranked), vec![2], "{query}");
            assert_eq!(ids(&reranked), vec![2, 1, 3], "{query}");
        }

        let both = rerank_neutral(&conn, 3, "net revenue of .NET");
        assert_eq!(boosted_ids(&both), vec![2, 3]);
    }

    #[test]
    fn dotted_net_does_not_mention_net_without_a_dotted_entity() {
        let conn = entity_connection(&[(2, "net", "[]"), (3, "Network", r#"["net"]"#)]);

        let dotted = rerank_neutral(&conn, 3, "upgrade to .net 9");
        assert_eq!(boosted_ids(&dotted), Vec::<i64>::new());
        assert_eq!(ids(&dotted), vec![1, 2, 3]);

        let plain = rerank_neutral(&conn, 3, "net revenue");
        assert_eq!(boosted_ids(&plain), vec![2, 3]);
        assert_eq!(ids(&plain), vec![2, 3, 1]);
    }

    #[test]
    fn dotted_net_stays_distinct_from_net_inside_phrases() {
        let conn = entity_connection(&[
            (2, "net core", "[]"),
            (3, ".NET Core", "[]"),
            (4, "net", "[]"),
            (5, ".NET", "[]"),
            (6, "ASP.NET", "[]"),
            (7, ".NET Foundation", "[]"),
            (8, "net foundation", "[]"),
        ]);
        let cases: [(&str, &[i64]); 9] = [
            (".NET Core", &[3, 5]),
            ("migrar para .net core 9", &[3, 5]),
            ("net core", &[2, 4]),
            (".NET Foundation", &[5, 7]),
            ("net foundation", &[4, 8]),
            // A dot inside a word separates: `ASP.NET` is `asp` and `net`, not `.net`
            ("ASP.NET", &[4, 6]),
            ("asp net", &[4, 6]),
            ("asp .net", &[5]),
            ("ASP.NET Core", &[2, 4, 6]),
        ];
        for (query, boosted) in cases {
            let reranked = rerank_neutral(&conn, 8, query);
            assert_eq!(boosted_ids(&reranked), boosted, "{query}");
        }
    }

    #[test]
    fn aliases_with_dotted_net_match_only_their_own_spelling() {
        let conn = entity_connection(&[
            (2, "Dotnet Core", r#"["net core"]"#),
            (3, "CoreCLR", r#"[".NET Core"]"#),
            // The alias adds the spelling that the name does not match
            (4, "net core", r#"[".NET Core"]"#),
            (5, "Web Stack", r#"["ASP.NET"]"#),
            (6, "DNF", r#"[".NET Foundation"]"#),
        ]);
        let cases: [(&str, &[i64]); 7] = [
            (".NET Core", &[3, 4]),
            ("net core", &[2, 4]),
            (".NET Foundation", &[6]),
            ("net foundation", &[]),
            ("ASP.NET", &[5]),
            ("asp .net", &[]),
            ("ASP.NET Core", &[2, 4, 5]),
        ];
        for (query, boosted) in cases {
            let reranked = rerank_neutral(&conn, 6, query);
            assert_eq!(boosted_ids(&reranked), boosted, "{query}");
        }
    }

    #[test]
    fn leading_dot_of_other_words_stays_optional() {
        let conn = entity_connection(&[(2, "env", "[]"), (3, ".env", "[]"), (4, "GitHub", "[]")]);
        // The dot is optional in the query only, so `.env` mentions both entities
        let cases: [(&str, &[i64], &[i64]); 8] = [
            (".github/workflows", &[4], &[4, 1, 2, 3]),
            ("edit (.github).", &[4], &[4, 1, 2, 3]),
            ("where is .env", &[2, 3], &[2, 3, 1, 4]),
            ("copy \".env\", then stop.", &[2, 3], &[2, 3, 1, 4]),
            ("env", &[2], &[2, 1, 3, 4]),
            ("wait...env", &[2], &[2, 1, 3, 4]),
            (".env, .github", &[2, 3, 4], &[2, 3, 4, 1]),
            (".environment", &[], &[1, 2, 3, 4]),
        ];
        for (query, boosted, order) in cases {
            let reranked = rerank_neutral(&conn, 4, query);
            assert_eq!(boosted_ids(&reranked), boosted, "{query}");
            assert_eq!(ids(&reranked), order, "{query}");
        }
    }

    #[test]
    fn words_keep_only_symbols_that_belong_to_names() {
        let cases: [(&str, &[&str]); 15] = [
            (".github/workflows", &[".github", "workflows"]),
            ("cp .env.local", &["cp", ".env", "local"]),
            ("usamos C++.", &["usamos", "c++"]),
            ("C++17", &["c++", "17"]),
            ("(C#)", &["c#"]),
            ("C#/.NET", &["c#", ".net"]),
            ("fim. NET", &["fim", "net"]),
            ("fim.NET", &["fim", "net"]),
            ("#hashtag PR#294", &["hashtag", "pr", "294"]),
            ("a+b Disney+", &["a", "b", "disney"]),
            ("node.js, e.g. v1.5", &["node", "js", "e", "g", "v1", "5"]),
            ("...and .5", &["and", "5"]),
            ("+ # . ++", &[]),
            ("東京タワー", &["東京", "タワー"]),
            ("東京の.NET会議", &["東京", "の", ".net", "会議"]),
        ];
        for (text, expected) in cases {
            let actual: Vec<String> = words(text).into_iter().map(|word| word.text).collect();
            assert_eq!(actual, expected, "{text}");
        }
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
                max_rerank_candidates: 0,
                ..Default::default()
            },
        ];
        for config in configs {
            for n in [0, 1, 2, 5] {
                let scores = rrf_scores(n);
                let results = results_with_scores("Shared neutral content", &scores);
                let reranked = Reranker::with_config(config.clone()).rerank(results, "query", None);
                assert_rerank_contract(&reranked, n);
                assert_eq!(ids(&reranked), (1..=n as i64).collect::<Vec<_>>());
                assert_eq!(final_scores(&reranked), scores);
            }
        }
    }

    fn final_scores(reranked: &[RerankResult]) -> Vec<f32> {
        reranked.iter().map(|r| r.rerank_info.final_score).collect()
    }

    #[test]
    fn sets_below_min_results_share_the_strategy_scale() {
        for strategy in REORDERING_STRATEGIES {
            for (n, min_results) in [(0, 3), (1, 3), (2, 3), (3, 3), (5, 6)] {
                for raw in [rrf_scores(n), [0.99, 0.9, 0.8, 0.7, 0.6][..n].to_vec()] {
                    let rerank = |min_results| {
                        let config = RerankConfig {
                            strategy,
                            min_results,
                            ..Default::default()
                        };
                        let results = results_with_scores("Shared neutral content", &raw);
                        Reranker::with_config(config).rerank(results, "release checklist", None)
                    };
                    let reranked = rerank(min_results);

                    assert_rerank_contract(&reranked, n);
                    assert_eq!(ids(&reranked), (1..=n as i64).collect::<Vec<_>>());
                    // Same scores as when every size may be reordered
                    assert_eq!(final_scores(&reranked), final_scores(&rerank(0)));

                    let normalized = normalize_scores(&raw);
                    for (i, item) in reranked.iter().enumerate() {
                        let info = &item.rerank_info;
                        assert_eq!(info.original_score, raw[i]);
                        assert!(info.components.type_relevance > 0.0);
                        let expected = if strategy == RerankStrategy::MultiSignal {
                            info.rerank_score
                        } else {
                            0.6 * normalized[i] + 0.4 * info.rerank_score
                        };
                        assert!((info.final_score - expected).abs() < 1e-6, "{info:?}");
                    }
                    if let Some(first) = reranked.first() {
                        let top = first.rerank_info.final_score;
                        if strategy == RerankStrategy::MultiSignal {
                            assert!((top - 2.0 / 61.0).abs() < 1e-6, "{top}");
                        } else {
                            assert!((0.6..=1.0).contains(&top), "{top}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn min_results_blocks_reordering_but_not_scoring() {
        // Equal and near-equal original scores: the other signals outweigh both
        for scores in [[0.5, 0.5], [0.0164, 0.0161]] {
            let rerank = |min_results| {
                let mut results = results_with_scores("Shared neutral content", &scores);
                results[1].memory.content = "The release checklist".to_string();
                let config = RerankConfig {
                    min_results,
                    ..Default::default()
                };
                Reranker::with_config(config).rerank(results, "release checklist", None)
            };

            assert_eq!(ids(&rerank(2)), vec![2, 1]);

            let kept = rerank(3);
            assert_rerank_contract(&kept, 2);
            assert_eq!(ids(&kept), vec![1, 2]);
            let (first, second) = (&kept[0].rerank_info, &kept[1].rerank_info);
            assert!(second.rerank_score > first.rerank_score);
            // Capped at the preceding result
            assert_eq!(second.final_score, first.final_score);
        }
    }

    #[test]
    fn close_scores_stay_close_for_any_result_count() {
        for [best, close, far] in [[0.0164, 0.0161, 0.001], [0.82, 0.8, 0.5]] {
            let rerank = |scores: &[f32]| {
                let results = results_with_scores("Shared neutral content", scores);
                final_scores(&Reranker::new().rerank(results, "release checklist", None))
            };
            let pair = rerank(&[best, close]);
            let trio = rerank(&[best, close, far]);

            assert!(pair[0] > pair[1], "{pair:?}");
            assert!(pair[1] > 0.95 * pair[0], "{pair:?}");
            // A third result does not move the first two
            assert_eq!(pair, trio[..2]);
            assert!(trio[1] > trio[2], "{trio:?}");
        }
    }

    #[test]
    fn tail_scores_keep_ratios_order_and_genuine_ties() {
        let window: [f32; 3] = [0.9, 0.8, 0.7];
        let tail: [f32; 5] = [0.6, 0.5, 0.5, 0.25, 0.0];
        for strategy in REORDERING_STRATEGIES {
            // BM25-like scores lie above the reranked ones, RRF-like ones below
            for scale in [1.0_f32, 0.001] {
                let scores: Vec<f32> = window.iter().chain(&tail).map(|s| s * scale).collect();
                let reranker = Reranker::with_config(RerankConfig {
                    strategy,
                    max_rerank_candidates: window.len(),
                    ..Default::default()
                });
                let results = results_with_scores("Shared neutral content", &scores);

                let reranked = reranker.rerank(results, "release checklist", None);

                assert_rerank_contract(&reranked, scores.len());
                assert_eq!(ids(&reranked)[3..], [4, 5, 6, 7, 8]);
                let finals = final_scores(&reranked);
                assert!(finals[2] > 0.0);
                for (raw, actual) in tail.iter().zip(&finals[3..]) {
                    let expected = finals[2] * raw / 0.7;
                    assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
                }
                assert!(finals[2] > finals[3] && finals[3] > finals[4]);
                assert_eq!(finals[4], finals[5]);
                assert!(finals[5] > finals[6] && finals[6] > finals[7]);
            }
        }
    }

    #[test]
    fn long_tails_have_no_artificial_ties() {
        let bm25_scores: Vec<f32> = (0..200).map(|i| 0.99 - 0.002 * i as f32).collect();
        for strategy in REORDERING_STRATEGIES {
            for scores in [bm25_scores.clone(), rrf_scores(200)] {
                let reranker = Reranker::with_config(RerankConfig {
                    strategy,
                    ..Default::default()
                });
                let results = results_with_scores("Shared neutral content", &scores);

                let reranked = reranker.rerank(results, "release checklist", None);

                assert_rerank_contract(&reranked, 200);
                for pair in final_scores(&reranked)[99..].windows(2) {
                    assert!(pair[0] > pair[1], "{strategy:?}: {pair:?}");
                }
            }
        }
    }

    #[test]
    fn scale_tail_scores_handles_zero_negative_and_non_finite_values() {
        assert!(scale_tail_scores(0.5, 1.0, &[]).is_empty());
        assert_eq!(
            scale_tail_scores(0.5, 1.0, &[1.0, 0.5, 0.5, 0.25, 0.0]),
            vec![0.5, 0.25, 0.25, 0.125, 0.0]
        );
        // All equal, including to the window: genuine ties
        for score in [0.0, 0.25, -0.25] {
            assert_eq!(scale_tail_scores(0.5, score, &[score; 2]), vec![0.5; 2]);
        }
        // Negative scores keep their relative gaps
        assert_eq!(
            scale_tail_scores(0.5, 1.0, &[0.0, -0.5, -1.0]),
            vec![0.25, 0.125, 0.0]
        );
        // No room between zero and the last reranked score
        assert_eq!(scale_tail_scores(0.0, 1.0, &[0.5, 0.25]), vec![-0.5, -0.75]);
        assert_eq!(
            scale_tail_scores(-1.0, 1.0, &[0.5, 0.25]),
            vec![-1.5, -1.75]
        );
        // Non-finite and out-of-order scores inherit the preceding score
        assert_eq!(
            scale_tail_scores(0.5, 1.0, &[f32::NAN, 0.5, f32::INFINITY, 0.25]),
            vec![0.5, 0.25, 0.25, 0.125]
        );
        assert_eq!(scale_tail_scores(0.5, 1.0, &[0.25, 0.5]), vec![0.125; 2]);
        // No finite score in the window, then none at all
        assert_eq!(
            scale_tail_scores(0.5, f32::NEG_INFINITY, &[1.0, 0.5]),
            vec![0.5, 0.25]
        );
        assert_eq!(
            scale_tail_scores(0.5, f32::NEG_INFINITY, &[f32::NAN]),
            vec![0.5]
        );
    }

    #[test]
    fn normalize_scores_handles_gaps_ties_and_non_finite_values() {
        assert!(normalize_scores(&[]).is_empty());
        // Nothing to separate, whatever the sign
        for score in [0.3, 0.0, -0.3, f32::MIN_POSITIVE] {
            assert_eq!(normalize_scores(&[score]), vec![1.0]);
            assert_eq!(normalize_scores(&[score, score]), vec![1.0, 1.0]);
        }
        // Ratios to the maximum, zero included
        let tied = normalize_scores(&[1.0, 0.75, 0.75, 0.5]);
        assert_eq!(tied, vec![1.0, 0.75, 0.75, 0.5]);
        assert_eq!(normalize_scores(&[0.5, 0.25, 0.0]), vec![1.0, 0.5, 0.0]);
        let close = normalize_scores(&[0.0164, 0.0161]);
        assert_eq!(close[0], 1.0);
        assert!((close[1] - 0.0161 / 0.0164).abs() < 1e-6, "{close:?}");
        // The lowest negative score is the zero point
        assert_eq!(normalize_scores(&[0.5, 0.0, -0.5]), vec![1.0, 0.5, 0.0]);
        assert_eq!(normalize_scores(&[0.0, -0.5]), vec![1.0, 0.0]);
        assert_eq!(normalize_scores(&[-1.0, -2.0, -3.0]), vec![1.0, 0.5, 0.0]);
        assert_eq!(normalize_scores(&[f32::MAX, f32::MIN]), vec![1.0, 0.0]);
        // Non-finite scores never reach the others
        let non_finite = normalize_scores(&[f32::NAN, 1.0, f32::INFINITY, 0.5]);
        assert_eq!(non_finite, vec![0.0, 1.0, 0.0, 0.5]);
        let none_finite = normalize_scores(&[f32::NAN, f32::NEG_INFINITY]);
        assert_eq!(none_finite, vec![0.0, 0.0]);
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
