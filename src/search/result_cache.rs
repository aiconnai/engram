//! Search Result Caching with Adaptive Thresholds (Phase 4 - ENG-36)
//!
//! Provides caching for search results with:
//! - Similarity-based cache lookup (not just exact query match)
//! - Adaptive threshold adjustment based on feedback
//! - TTL-based expiration
//! - A total byte budget, enforced by evicting the oldest entries
//! - Cache invalidation on memory changes

use crate::types::{MemoryType, SearchResult};
use dashmap::DashMap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Filter parameters that affect cache key generation
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CacheFilterParams {
    pub workspace: Option<String>,
    pub tier: Option<String>,
    pub memory_types: Option<Vec<MemoryType>>,
    pub include_archived: bool,
    pub include_transcripts: bool,
    pub tags: Option<Vec<String>>,
    /// When true, this is a global (cross-workspace) search. Distinguishes
    /// from a workspace-unfiltered non-global search in the cache key.
    pub global: bool,
    /// Reranking strategy (e.g. "none", "heuristic", "multi_signal")
    #[serde(default)]
    pub rerank_strategy: Option<String>,
    /// Whether policy-based reranking is applied
    #[serde(default)]
    pub policy_rerank: bool,
    /// Requested result count: a cached answer for one `limit` must not be served
    /// for another (coverage-map gap G-3).
    #[serde(default)]
    pub limit: Option<i64>,
    /// `min_score` as raw bits (`f32` is not `Hash`/`Eq`).
    #[serde(default)]
    pub min_score_bits: Option<u32>,
    /// Forced search strategy, if any.
    #[serde(default)]
    pub strategy: Option<String>,
    /// Scope filter, serialized.
    #[serde(default)]
    pub scope: Option<String>,
    /// Multi-workspace filter.
    #[serde(default)]
    pub workspaces: Option<Vec<String>>,
    /// Hierarchical scope-path prefix filter.
    #[serde(default)]
    pub scope_path: Option<String>,
    /// Advanced filter expression, serialized.
    #[serde(default)]
    pub filter: Option<String>,
    /// Pagination offset.
    #[serde(default)]
    pub offset: Option<i64>,
}

impl CacheFilterParams {
    /// Estimated heap bytes behind the parameters.
    fn heap_bytes(&self) -> usize {
        let strings = [
            &self.workspace,
            &self.tier,
            &self.rerank_strategy,
            &self.strategy,
            &self.scope,
            &self.scope_path,
            &self.filter,
        ];
        let lists = [&self.tags, &self.workspaces];
        strings.into_iter().map(optional_bytes).sum::<usize>()
            + lists
                .into_iter()
                .flatten()
                .map(|list| strings_bytes(list))
                .sum::<usize>()
            + self
                .memory_types
                .as_ref()
                .map_or(0, |types| types.capacity() * size_of::<MemoryType>())
    }
}

fn optional_bytes(text: &Option<String>) -> usize {
    text.as_ref().map_or(0, String::capacity)
}

fn strings_bytes(strings: &[String]) -> usize {
    strings
        .iter()
        .map(|text| size_of::<String>() + text.capacity())
        .sum()
}

fn json_member_bytes((key, value): (&String, &Value)) -> usize {
    size_of::<(String, Value)>() + key.capacity() + json_heap_bytes(value)
}

fn json_heap_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.capacity(),
        Value::Array(items) => items
            .iter()
            .map(|item| size_of::<Value>() + json_heap_bytes(item))
            .sum(),
        Value::Object(members) => members.iter().map(json_member_bytes).sum(),
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

/// Estimated heap bytes behind one result, on top of the struct itself.
fn result_heap_bytes(result: &SearchResult) -> usize {
    let memory = &result.memory;
    let optional = [
        &memory.owner_id,
        &memory.content_hash,
        &memory.trigger_pattern,
        &memory.media_url,
    ];
    memory.content.capacity()
        + memory.workspace.capacity()
        + memory.scope.scope_id().map_or(0, str::len)
        + optional.into_iter().map(optional_bytes).sum::<usize>()
        + strings_bytes(&memory.tags)
        + memory.metadata.iter().map(json_member_bytes).sum::<usize>()
        + strings_bytes(&result.match_info.matched_terms)
        + strings_bytes(&result.match_info.highlights)
}

/// A cached search result entry
#[derive(Debug)]
pub struct CachedSearchResult {
    /// Hash of the original query
    pub query_hash: u64,
    /// The query embedding (for similarity matching)
    pub query_embedding: Option<Vec<f32>>,
    /// Filter parameters used for this search
    pub filter_params: CacheFilterParams,
    /// The cached results
    pub results: Vec<SearchResult>,
    /// When this entry was created
    pub created_at: Instant,
    /// Number of times this cache entry was hit
    pub hit_count: AtomicU64,
    /// Feedback score (positive = good results, negative = bad)
    pub feedback_score: AtomicI64,
    /// Whether the results were ranked for a similar query, not for this one
    adopted: bool,
    /// Estimated bytes this entry retains, fixed at creation
    retained_bytes: usize,
}

impl CachedSearchResult {
    pub fn new(
        query_hash: u64,
        query_embedding: Option<Vec<f32>>,
        filter_params: CacheFilterParams,
        results: Vec<SearchResult>,
    ) -> Self {
        let retained_bytes = Self::OVERHEAD_BYTES
            + query_embedding
                .as_ref()
                .map_or(0, |embedding| embedding.capacity() * size_of::<f32>())
            + filter_params.heap_bytes()
            + results.capacity() * size_of::<SearchResult>()
            + results.iter().map(result_heap_bytes).sum::<usize>();
        Self {
            query_hash,
            query_embedding,
            filter_params,
            results,
            created_at: Instant::now(),
            hit_count: AtomicU64::new(0),
            feedback_score: AtomicI64::new(0),
            adopted: false,
            retained_bytes,
        }
    }

    /// The entry itself, its map slot and its 16-digit key.
    const OVERHEAD_BYTES: usize = size_of::<Self>() + size_of::<(String, Arc<Self>)>() + 16;

    /// Copy `source` for the similar query `query_hash`.
    ///
    /// The copy keeps the age of its source, so adopting never extends the life
    /// of a result. It has no embedding, so it only answers its own query and
    /// similarity never chains from one query to the next.
    fn adopted_from(source: &Self, query_hash: u64) -> Self {
        Self {
            created_at: source.created_at,
            adopted: true,
            ..Self::new(
                query_hash,
                None,
                source.filter_params.clone(),
                source.results.clone(),
            )
        }
    }

    /// Check if this entry is expired
    pub fn is_expired(&self, ttl: Duration) -> bool {
        self.created_at.elapsed() > ttl
    }

    /// Record a cache hit
    pub fn record_hit(&self) {
        self.hit_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Record feedback (positive or negative)
    pub fn record_feedback(&self, positive: bool) {
        if positive {
            self.feedback_score.fetch_add(1, Ordering::Relaxed);
        } else {
            self.feedback_score.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Configuration for the adaptive cache
#[derive(Debug, Clone)]
pub struct AdaptiveCacheConfig {
    /// Base similarity threshold for cache hits (default: 0.92)
    pub similarity_threshold: f32,
    /// Minimum similarity threshold (floor: 0.85)
    pub min_threshold: f32,
    /// Maximum similarity threshold (ceiling: 0.98)
    pub max_threshold: f32,
    /// Time-to-live for cache entries (default: 5 minutes)
    pub ttl_seconds: u64,
    /// Maximum number of cache entries (default: 1000)
    pub max_entries: usize,
    /// Maximum estimated bytes retained by all entries together (default: 64 MiB).
    /// A single answer larger than this is not cached.
    pub max_bytes: usize,
    /// Enable adaptive threshold adjustment
    pub adaptive_enabled: bool,
}

impl Default for AdaptiveCacheConfig {
    fn default() -> Self {
        Self {
            similarity_threshold: 0.92,
            min_threshold: 0.85,
            max_threshold: 0.98,
            ttl_seconds: 300, // 5 minutes
            max_entries: 1000,
            max_bytes: 64 * 1024 * 1024,
            adaptive_enabled: true,
        }
    }
}

/// Most rejections remembered at once (roughly 120 KiB). They have this limit of
/// their own instead of counting towards `max_bytes`.
const MAX_REJECTIONS: usize = 1024;

/// Queries that may not adopt a similar query's listing for now, because the last
/// one they adopted got negative feedback.
///
/// Maps the cache key of the query to the creation time of the rejected listing.
/// The rejection therefore ends when that listing would have expired.
///
/// The number next to that time is the order of registration, which breaks ties.
/// The second field is the next number to give out.
#[derive(Default)]
struct Rejections(HashMap<String, (Instant, u64)>, u64);

impl Rejections {
    /// Remember a rejection. At the limit, forget the one that expires first, which
    /// can be the new one.
    fn insert(&mut self, cache_key: String, created_at: Instant) {
        if self.0.len() >= MAX_REJECTIONS
            && !self.0.contains_key(&cache_key)
            && !forget_first_to_expire(&mut self.0, created_at, |known| *known)
        {
            return;
        }
        let new = (created_at, self.1);
        self.1 += 1;
        // Different page sizes can have adopted sources of different ages. A record
        // that does not last longer now also keeps its place among tied ones.
        self.0
            .entry(cache_key)
            .and_modify(|known| {
                if created_at > known.0 {
                    *known = new;
                }
            })
            .or_insert(new);
    }

    fn contains(&self, cache_key: &str, ttl: Duration) -> bool {
        self.0
            .get(cache_key)
            .is_some_and(|(created_at, _)| created_at.elapsed() <= ttl)
    }

    fn remove_expired(&mut self, ttl: Duration) {
        self.0
            .retain(|_, (created_at, _)| created_at.elapsed() <= ttl);
    }
}

/// Most served adoptions remembered at once (roughly 130 KiB). Like the rejections,
/// they have this limit of their own instead of counting towards `max_bytes`.
const MAX_SERVED_ADOPTIONS: usize = 1024;

/// One served adoption. Holds hashes only, so the size of a record does not depend
/// on the query, the filters, the embedding or the results.
struct ServedAdoption {
    /// See [`SearchResultCache::feedback_key`]
    feedback_key: u64,
    /// Creation time of the adopted listing, not of the adoption
    created_at: Instant,
}

/// Listings that queries adopted and that are not expired yet, by rejection key.
///
/// Feedback can arrive after the adopted copy left the cache through a write, an
/// eviction or a commit elsewhere. This is how it still finds what to reject. A
/// query that got its own listing meanwhile is treated the same, because feedback
/// does not say which of the two it is about.
///
/// At the limit, which all workspaces share, the adoption that expires first is
/// forgotten, even if it is the new one. Late feedback on that one rejects nothing
/// unless its copy is still cached.
///
/// Numbered like [`Rejections`].
#[derive(Default)]
struct ServedAdoptions(HashMap<String, (ServedAdoption, u64)>, u64);

impl ServedAdoptions {
    fn insert(&mut self, cache_key: String, served: ServedAdoption) {
        let created_at = served.created_at;
        if self.0.len() >= MAX_SERVED_ADOPTIONS
            && !self.0.contains_key(&cache_key)
            && !forget_first_to_expire(&mut self.0, created_at, |(known, number)| {
                (known.created_at, *number)
            })
        {
            return;
        }
        let new_number = self.1;
        self.1 += 1;
        // As for rejections, page sizes share a key but not always a source.
        self.0
            .entry(cache_key)
            .and_modify(|(known, number)| {
                if created_at > known.created_at {
                    known.created_at = created_at;
                    *number = new_number;
                }
            })
            .or_insert((served, new_number));
    }

    /// Remove the adoptions that feedback on `feedback_key` is about, and return
    /// the key and the listing's creation time of those that are not expired.
    fn take(&mut self, feedback_key: u64, ttl: Duration) -> Vec<(String, Instant)> {
        let mut taken = Vec::new();
        self.0.retain(|cache_key, (served, _)| {
            let selected = served.feedback_key == feedback_key;
            if selected && served.created_at.elapsed() <= ttl {
                taken.push((cache_key.clone(), served.created_at));
            }
            !selected
        });
        taken
    }

    fn remove_expired(&mut self, ttl: Duration) {
        self.0
            .retain(|_, (known, _)| known.created_at.elapsed() <= ttl);
    }
}

/// Make room for a new record of a listing created at `new_created_at`, by dropping
/// the record whose listing is the oldest.
///
/// Returns `false` and drops nothing if the new record would expire before all
/// others. On a tie the record registered first goes, so the new one gets the room.
/// `order` returns a record's creation time and its number, unique in the history.
fn forget_first_to_expire<T>(
    remembered: &mut HashMap<String, T>,
    new_created_at: Instant,
    order: impl Fn(&T) -> (Instant, u64),
) -> bool {
    let first = remembered
        .iter()
        .map(|(cache_key, record)| (order(record), cache_key))
        .min_by_key(|(order, _)| *order);
    if let Some(((first_created_at, _), first)) = first {
        if new_created_at < first_created_at {
            return false;
        }
        let first = first.clone();
        remembered.remove(&first);
    }
    true
}

/// State that must change together with the entry map.
#[derive(Default)]
struct Ledger {
    /// Sum of `retained_bytes` over all entries
    retained_bytes: usize,
    rejections: Rejections,
    adoptions: ServedAdoptions,
}

/// Search result cache with adaptive thresholds
pub struct SearchResultCache {
    /// SQLite data_version is connection-local. A handler's cache is paired
    /// with one Storage connection, never a round-robin pool.
    data_version: AtomicI64,
    /// Cached entries keyed by cache key (query_hash + filter_hash)
    entries: DashMap<String, Arc<CachedSearchResult>>,
    /// Byte count, rejections and served adoptions. Every insertion and removal in
    /// `entries` holds this lock, so they always agree. Take it before touching the
    /// map, never while holding a map guard. Exact lookups that hit do not need it.
    ledger: Mutex<Ledger>,
    /// Configuration
    config: AdaptiveCacheConfig,
    /// Current adaptive threshold
    current_threshold: std::sync::atomic::AtomicU32,
    /// Cache statistics
    stats: CacheStats,
}

/// Cache statistics
#[derive(Debug, Default)]
pub struct CacheStats {
    pub hits: AtomicU64,
    pub exact_hits: AtomicU64,
    pub semantic_hits: AtomicU64,
    pub misses: AtomicU64,
    pub invalidations: AtomicU64,
    pub evictions: AtomicU64,
}

impl CacheStats {
    pub fn hit_rate(&self) -> f64 {
        let hits = self.hits.load(Ordering::Relaxed);
        let misses = self.misses.load(Ordering::Relaxed);
        let total = hits + misses;
        if total == 0 {
            0.0
        } else {
            hits as f64 / total as f64
        }
    }
}

/// Cache lookup result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStatsResponse {
    pub entries: usize,
    pub hits: u64,
    pub exact_hits: u64,
    pub semantic_hits: u64,
    pub misses: u64,
    pub hit_rate: f64,
    pub invalidations: u64,
    pub evictions: u64,
    pub current_threshold: f32,
    pub ttl_seconds: u64,
    /// Estimated bytes retained by all entries
    #[serde(default)]
    pub bytes_used: usize,
    /// Budget for `bytes_used`
    #[serde(default)]
    pub max_bytes: usize,
}

impl SearchResultCache {
    pub fn new(config: AdaptiveCacheConfig) -> Self {
        let threshold_bits = config.similarity_threshold.to_bits();
        Self {
            entries: DashMap::new(),
            ledger: Mutex::new(Ledger::default()),
            data_version: AtomicI64::new(-1),
            current_threshold: std::sync::atomic::AtomicU32::new(threshold_bits),
            config,
            stats: CacheStats::default(),
        }
    }

    /// Call under the same Storage lock as cache lookups and fills. A peer
    /// commit can add hits to a cached miss, so ID eviction is insufficient.
    pub(crate) fn observe_peer_commits(&self, conn: &rusqlite::Connection) -> rusqlite::Result<()> {
        let current: i64 = conn.query_row("PRAGMA main.data_version", [], |row| row.get(0))?;
        let previous = self.data_version.swap(current, Ordering::Relaxed);
        if previous != current {
            // Not `clear`: a commit elsewhere does not withdraw a rejection.
            self.invalidate_all();
        }
        Ok(())
    }

    /// Get current similarity threshold
    pub fn current_threshold(&self) -> f32 {
        f32::from_bits(self.current_threshold.load(Ordering::Relaxed))
    }

    /// Generate cache key from query hash and filter params
    fn cache_key(query_hash: u64, filters: &CacheFilterParams) -> String {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        query_hash.hash(&mut hasher);
        filters.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    /// Hash a query string
    pub fn hash_query(query: &str) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        query.to_lowercase().trim().hash(&mut hasher);
        hasher.finish()
    }

    /// Calculate cosine similarity between two embeddings
    #[inline]
    fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
        super::vector::cosine_similarity(a, b)
    }

    /// Fast-path exact query match lookup (Tier 1).
    ///
    /// Checks for a cached result with exact query hash match without
    /// requiring an embedding vector.
    pub fn get_exact(&self, query: &str, filters: &CacheFilterParams) -> Option<Vec<SearchResult>> {
        self.get_exact_page(query, filters, 0, usize::MAX)
    }

    /// Read just the requested portion without cloning the rest of a listing.
    pub(crate) fn get_exact_page(
        &self,
        query: &str,
        filters: &CacheFilterParams,
        offset: usize,
        limit: usize,
    ) -> Option<Vec<SearchResult>> {
        let query_hash = Self::hash_query(query);
        let cache_key = Self::cache_key(query_hash, filters);
        let ttl = Duration::from_secs(self.config.ttl_seconds);

        if let Some(entry) = self.entries.get(&cache_key) {
            if !entry.is_expired(ttl) {
                entry.record_hit();
                self.stats.hits.fetch_add(1, Ordering::Relaxed);
                self.stats.exact_hits.fetch_add(1, Ordering::Relaxed);
                return Some(
                    entry
                        .results
                        .iter()
                        .skip(offset)
                        .take(limit)
                        .cloned()
                        .collect(),
                );
            } else {
                drop(entry);
                let retained = &mut self.ledger.lock().retained_bytes;
                // Check again: a fresh answer may have replaced it meanwhile.
                let expired = self
                    .entries
                    .remove_if(&cache_key, |_, entry| entry.is_expired(ttl));
                if let Some((_, expired)) = expired {
                    *retained = retained.saturating_sub(expired.retained_bytes);
                }
            }
        }
        None
    }

    /// Semantic similarity match lookup (Tier 2).
    ///
    /// Scans cached entries with identical filter parameters and evaluates cosine
    /// similarity against `query_embedding`. Returns results from the highest-similarity
    /// matching entry exceeding `current_threshold`.
    ///
    /// It does not know the query text, so it cannot honor negative feedback.
    pub fn get_semantic(
        &self,
        query_embedding: &[f32],
        filters: &CacheFilterParams,
    ) -> Option<Vec<SearchResult>> {
        self.best_semantic_match(query_embedding, filters)
            .map(|entry| entry.results.clone())
    }

    /// Answer `query` with the first `limit` results of the most similar cached
    /// query, and keep that whole listing under `query` for its later pages.
    ///
    /// Returns `None` while `query` has a rejected listing that is not expired.
    /// Every source is refused, because several can carry the same listing.
    pub(crate) fn adopt_semantic(
        &self,
        query: &str,
        query_embedding: &[f32],
        filters: &CacheFilterParams,
        limit: usize,
    ) -> Option<Vec<SearchResult>> {
        // Held from the checks to the insertion: an invalidation or a rejection
        // in between would miss the copy.
        let mut ledger = self.ledger.lock();
        if self.is_rejected(&ledger.rejections, query, filters) {
            return None;
        }
        let source = self.best_semantic_match(query_embedding, filters)?;
        let page = source.results.iter().take(limit).cloned().collect();
        let adopted = CachedSearchResult::adopted_from(&source, Self::hash_query(query));
        let served = ServedAdoption {
            feedback_key: Self::feedback_key(adopted.query_hash, filters),
            created_at: adopted.created_at,
        };
        let rejection_key = Self::rejection_key(adopted.query_hash, filters);
        ledger.adoptions.insert(rejection_key, served);
        self.store(&mut ledger.retained_bytes, adopted);
        Some(page)
    }

    // Paging changes the slice, not which rejection applies to a listing.
    fn rejection_key(query_hash: u64, filters: &CacheFilterParams) -> String {
        if filters.limit.is_none() && filters.offset.is_none() {
            return Self::cache_key(query_hash, filters);
        }
        let mut key = filters.clone();
        key.limit = None;
        key.offset = None;
        Self::cache_key(query_hash, &key)
    }

    /// Hash of all that feedback identifies: the query and the workspace.
    fn feedback_key(query_hash: u64, filters: &CacheFilterParams) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        query_hash.hash(&mut hasher);
        filters.workspace.hash(&mut hasher);
        hasher.finish()
    }

    /// Whether `query` may not adopt a listing under `filters` for now.
    fn is_rejected(
        &self,
        rejections: &Rejections,
        query: &str,
        filters: &CacheFilterParams,
    ) -> bool {
        if rejections.0.is_empty() {
            return false;
        }
        let cache_key = Self::rejection_key(Self::hash_query(query), filters);
        rejections.contains(&cache_key, Duration::from_secs(self.config.ttl_seconds))
    }

    /// Most similar live entry above the threshold, recorded as a semantic hit.
    fn best_semantic_match(
        &self,
        query_embedding: &[f32],
        filters: &CacheFilterParams,
    ) -> Option<Arc<CachedSearchResult>> {
        let threshold = self.current_threshold();
        let mut best_similarity = -1.0_f32;
        let mut best_entry: Option<Arc<CachedSearchResult>> = None;

        for entry in self.entries.iter() {
            if entry.filter_params != *filters {
                continue;
            }

            if entry.is_expired(Duration::from_secs(self.config.ttl_seconds)) {
                continue;
            }

            if let Some(ref cached_embedding) = entry.query_embedding {
                let similarity = Self::cosine_similarity(query_embedding, cached_embedding);
                if similarity >= threshold && similarity > best_similarity {
                    best_similarity = similarity;
                    best_entry = Some(Arc::clone(entry.value()));
                }
            }
        }

        if let Some(entry) = &best_entry {
            entry.record_hit();
            self.stats.hits.fetch_add(1, Ordering::Relaxed);
            self.stats.semantic_hits.fetch_add(1, Ordering::Relaxed);
        }

        best_entry
    }

    /// Try to get cached results for a query.
    ///
    /// If `query_embedding` is `None`, performs an exact match lookup.
    /// If `query_embedding` is provided, performs exact match first, falling
    /// back to semantic cosine similarity lookup above `current_threshold`.
    pub fn get(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        filters: &CacheFilterParams,
    ) -> Option<Vec<SearchResult>> {
        // Fast path: exact match
        if let Some(results) = self.get_exact(query, filters) {
            return Some(results);
        }

        // Semantic path if embedding provided and the query rejected no listing
        let query_embedding = query_embedding
            .filter(|_| !self.is_rejected(&self.ledger.lock().rejections, query, filters));
        if let Some(embedding) = query_embedding {
            if let Some(results) = self.get_semantic(embedding, filters) {
                return Some(results);
            }
        }

        self.stats.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Store search results in cache, unless they alone exceed the byte budget
    pub fn put(
        &self,
        query: &str,
        query_embedding: Option<Vec<f32>>,
        filters: CacheFilterParams,
        results: Vec<SearchResult>,
    ) {
        let query_hash = Self::hash_query(query);
        let entry = CachedSearchResult::new(query_hash, query_embedding, filters, results);
        self.store(&mut self.ledger.lock().retained_bytes, entry);
    }

    /// Insert `entry`, evicting the oldest ones until it fits both limits.
    /// `retained` is the byte count of the locked `ledger`, here and below.
    fn store(&self, retained: &mut usize, entry: CachedSearchResult) {
        let cache_key = Self::cache_key(entry.query_hash, &entry.filter_params);

        // The previous answer is outdated even if the new one does not fit.
        if let Some((_, replaced)) = self.entries.remove(&cache_key) {
            *retained = retained.saturating_sub(replaced.retained_bytes);
        }

        let max_bytes = self.config.max_bytes;
        if entry.retained_bytes > max_bytes {
            tracing::debug!(
                entry_bytes = entry.retained_bytes,
                max_bytes,
                "Search result exceeds the cache byte budget; not cached"
            );
            return;
        }

        while self.entries.len() >= self.config.max_entries
            || retained.saturating_add(entry.retained_bytes) > max_bytes
        {
            if !self.evict_oldest(retained) {
                // No slot is available when the entry limit is zero.
                return;
            }
        }

        *retained = retained.saturating_add(entry.retained_bytes);
        self.entries.insert(cache_key, Arc::new(entry));
    }

    /// Evict the oldest entry. Returns `false` when there is none.
    fn evict_oldest(&self, retained: &mut usize) -> bool {
        let mut oldest: Option<(Instant, String)> = None;

        for entry in self.entries.iter() {
            if oldest
                .as_ref()
                .is_none_or(|(created_at, _)| entry.created_at < *created_at)
            {
                oldest = Some((entry.created_at, entry.key().clone()));
            }
        }

        let Some((_, evicted)) = oldest.and_then(|(_, key)| self.entries.remove(&key)) else {
            return false;
        };
        *retained = retained.saturating_sub(evicted.retained_bytes);
        self.stats.evictions.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Remove every entry that `discard` selects. Returns how many.
    fn discard_where(
        &self,
        retained: &mut usize,
        mut discard: impl FnMut(&CachedSearchResult) -> bool,
    ) -> usize {
        let mut discarded = 0usize;
        self.entries.retain(|_, entry| {
            let selected = discard(entry);
            if selected {
                *retained = retained.saturating_sub(entry.retained_bytes);
                discarded += 1;
            }
            !selected
        });
        discarded
    }

    /// Like [`Self::discard_where`], counted as invalidations.
    fn invalidate_where(
        &self,
        retained: &mut usize,
        discard: impl FnMut(&CachedSearchResult) -> bool,
    ) -> usize {
        let invalidated = self.discard_where(retained, discard);
        self.stats
            .invalidations
            .fetch_add(invalidated as u64, Ordering::Relaxed);
        invalidated
    }

    /// Remove expired entries, rejections and served adoptions
    pub fn remove_expired(&self) {
        let ttl = Duration::from_secs(self.config.ttl_seconds);
        let mut ledger = self.ledger.lock();
        ledger.rejections.remove_expired(ttl);
        ledger.adoptions.remove_expired(ttl);
        self.discard_where(&mut ledger.retained_bytes, |entry| entry.is_expired(ttl));
    }

    /// Invalidate cache entries for a specific workspace.
    ///
    /// Returns how many entries were evicted.
    pub fn invalidate_for_workspace(&self, workspace: Option<&str>) -> usize {
        let retained = &mut self.ledger.lock().retained_bytes;
        self.invalidate_where(retained, |v| match workspace {
            Some(ws) => {
                v.filter_params.workspace.as_deref() == Some(ws)
                    || v.filter_params.global
                    || (v.filter_params.workspace.is_none() && v.filter_params.workspaces.is_none())
                    || v.filter_params
                        .workspaces
                        .as_ref()
                        .is_some_and(|list| list.iter().any(|w| w == ws))
                    || v.results.iter().any(|r| r.memory.workspace == ws)
            }
            None => v.filter_params.workspace.is_none(),
        })
    }

    /// Invalidate cache entries that might contain a specific memory
    pub fn invalidate_for_memory(&self, memory_id: i64) {
        // Since we don't track which memories are in which cache entries,
        // we invalidate entries that could potentially contain this memory.
        // For now, we do a simple approach: invalidate all entries older than
        // a certain threshold or just clear all.
        // A more sophisticated approach would track memory IDs in each entry.
        let retained = &mut self.ledger.lock().retained_bytes;
        self.invalidate_where(retained, |v| {
            v.results.iter().any(|r| r.memory.id == memory_id)
        });
    }

    /// Invalidate every cache entry because the stored data changed. Returns how
    /// many entries were evicted.
    ///
    /// Unlike [`Self::clear`] it keeps rejections and served adoptions: a change to
    /// the data does not withdraw feedback, nor prevent it from arriving later.
    pub fn invalidate_all(&self) -> usize {
        self.invalidate_where(&mut self.ledger.lock().retained_bytes, |_| true)
    }

    /// Clear all cache entries. Returns how many entries were evicted.
    ///
    /// Also forgets rejections and served adoptions, which every invalidation
    /// keeps. Only for explicit requests, not for changes to the stored data.
    pub fn clear(&self) -> usize {
        let mut ledger = self.ledger.lock();
        let count = self.entries.len();
        self.entries.clear();
        *ledger = Ledger::default();
        self.stats
            .invalidations
            .fetch_add(count as u64, Ordering::Relaxed);
        count
    }

    /// Record feedback for a query (adjusts adaptive threshold).
    ///
    /// The MCP feedback contract identifies only the query and workspace.
    /// Drop all adopted variants of that pair, including filtered pages, and let
    /// none of them adopt again until the dropped listing would have expired.
    /// That includes served variants that already left the cache.
    /// Keep original results and entries in other workspaces.
    pub fn record_feedback(&self, query: &str, filters: &CacheFilterParams, positive: bool) {
        let query_hash = Self::hash_query(query);
        let matches = |entry: &CachedSearchResult| {
            entry.query_hash == query_hash && entry.filter_params.workspace == filters.workspace
        };
        for entry in self.entries.iter() {
            if matches(entry.value()) {
                entry.record_feedback(positive);
            }
        }
        if !positive {
            // One lock for both steps, so no adoption slips in between.
            let mut ledger = self.ledger.lock();
            let Ledger {
                retained_bytes,
                rejections,
                adoptions,
            } = &mut *ledger;
            self.invalidate_where(retained_bytes, |entry| {
                let rejected = entry.adopted && matches(entry);
                if rejected {
                    let cache_key = Self::rejection_key(entry.query_hash, &entry.filter_params);
                    rejections.insert(cache_key, entry.created_at);
                }
                rejected
            });
            let ttl = Duration::from_secs(self.config.ttl_seconds);
            let served = adoptions.take(Self::feedback_key(query_hash, filters), ttl);
            for (cache_key, created_at) in served {
                rejections.insert(cache_key, created_at);
            }
        }

        // Adjust threshold based on feedback
        if self.config.adaptive_enabled {
            self.adjust_threshold(positive);
        }
    }

    /// Adjust the similarity threshold based on feedback
    fn adjust_threshold(&self, positive: bool) {
        let current = self.current_threshold();
        let adjustment = 0.01; // 1% adjustment per feedback

        let new_threshold = if positive {
            // Positive feedback: can be more lenient (lower threshold)
            (current - adjustment).max(self.config.min_threshold)
        } else {
            // Negative feedback: be more strict (higher threshold)
            (current + adjustment).min(self.config.max_threshold)
        };

        self.current_threshold
            .store(new_threshold.to_bits(), Ordering::Relaxed);
    }

    /// Get cache statistics
    pub fn stats(&self) -> CacheStatsResponse {
        CacheStatsResponse {
            entries: self.entries.len(),
            hits: self.stats.hits.load(Ordering::Relaxed),
            exact_hits: self.stats.exact_hits.load(Ordering::Relaxed),
            semantic_hits: self.stats.semantic_hits.load(Ordering::Relaxed),
            misses: self.stats.misses.load(Ordering::Relaxed),
            hit_rate: self.stats.hit_rate(),
            invalidations: self.stats.invalidations.load(Ordering::Relaxed),
            evictions: self.stats.evictions.load(Ordering::Relaxed),
            current_threshold: self.current_threshold(),
            ttl_seconds: self.config.ttl_seconds,
            bytes_used: self.ledger.lock().retained_bytes,
            max_bytes: self.config.max_bytes,
        }
    }

    /// Start background expiration worker (call from main thread)
    pub fn start_expiration_worker(cache: Arc<Self>, interval_secs: u64) {
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(interval_secs));
            cache.remove_expired();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MemoryType;

    fn make_test_memory(id: i64, content: &str) -> crate::types::Memory {
        crate::types::Memory {
            id,
            content: content.to_string(),
            memory_type: MemoryType::Note,
            importance: 0.5,
            tags: vec![],
            access_count: 0,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            last_accessed_at: None,
            owner_id: None,
            visibility: Default::default(),
            version: 1,
            has_embedding: false,
            metadata: Default::default(),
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
        }
    }

    fn make_test_result(id: i64, content: &str, score: f32) -> SearchResult {
        SearchResult {
            memory: make_test_memory(id, content),
            score,
            match_info: crate::types::MatchInfo {
                strategy: crate::types::SearchStrategy::Hybrid,
                matched_terms: vec![],
                highlights: vec![],
                semantic_score: None,
                keyword_score: Some(score),
            },
        }
    }

    #[test]
    fn test_cache_put_get() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let results = vec![make_test_result(1, "test content", 0.9)];

        cache.put(
            "test query",
            None,
            CacheFilterParams::default(),
            results.clone(),
        );

        let cached = cache.get("test query", None, &CacheFilterParams::default());
        assert!(cached.is_some());
        assert_eq!(cached.unwrap().len(), 1);
    }

    #[test]
    fn test_cache_miss() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());

        let cached = cache.get("nonexistent", None, &CacheFilterParams::default());
        assert!(cached.is_none());
    }

    #[test]
    fn test_cache_invalidation() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let results = vec![make_test_result(1, "test", 0.9)];

        cache.put("query", None, CacheFilterParams::default(), results);

        // Verify it's cached
        assert!(cache
            .get("query", None, &CacheFilterParams::default())
            .is_some());

        // Invalidate for memory ID 1
        cache.invalidate_for_memory(1);

        // Should be gone
        assert!(cache
            .get("query", None, &CacheFilterParams::default())
            .is_none());
    }

    #[test]
    fn test_different_filters_different_cache() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let results1 = vec![make_test_result(1, "result 1", 0.9)];
        let results2 = vec![make_test_result(2, "result 2", 0.8)];

        let filters1 = CacheFilterParams {
            workspace: Some("ws1".to_string()),
            ..Default::default()
        };
        let filters2 = CacheFilterParams {
            workspace: Some("ws2".to_string()),
            ..Default::default()
        };

        cache.put("query", None, filters1.clone(), results1);
        cache.put("query", None, filters2.clone(), results2);

        let cached1 = cache.get("query", None, &filters1);
        let cached2 = cache.get("query", None, &filters2);

        assert!(cached1.is_some());
        assert!(cached2.is_some());
        assert_eq!(cached1.unwrap()[0].memory.id, 1);
        assert_eq!(cached2.unwrap()[0].memory.id, 2);
    }

    #[test]
    fn test_similarity_lookup() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            similarity_threshold: 0.9,
            ..Default::default()
        });

        let embedding = vec![1.0, 0.0, 0.0];
        let results = vec![make_test_result(1, "test", 0.9)];

        cache.put(
            "original query",
            Some(embedding.clone()),
            CacheFilterParams::default(),
            results,
        );

        // Same embedding should hit
        let cached = cache.get(
            "different query",
            Some(&embedding),
            &CacheFilterParams::default(),
        );
        assert!(cached.is_some());

        // Very similar embedding should hit
        let similar = vec![0.99, 0.1, 0.0];
        let cached = cache.get(
            "another query",
            Some(&similar),
            &CacheFilterParams::default(),
        );
        assert!(cached.is_some());

        // Different embedding should miss
        let different = vec![0.0, 1.0, 0.0];
        let cached = cache.get(
            "yet another",
            Some(&different),
            &CacheFilterParams::default(),
        );
        assert!(cached.is_none());
    }

    #[test]
    fn test_stats() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let results = vec![make_test_result(1, "test", 0.9)];

        // Miss
        cache.get("query", None, &CacheFilterParams::default());

        // Put
        cache.put("query", None, CacheFilterParams::default(), results);

        // Hit
        cache.get("query", None, &CacheFilterParams::default());
        cache.get("query", None, &CacheFilterParams::default());

        let stats = cache.stats();
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.hits, 2);
        assert!(stats.hit_rate > 0.6);
    }

    #[test]
    fn test_get_exact_short_circuits_without_embedding() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let results = vec![make_test_result(42, "exact hit", 0.95)];

        cache.put(
            "exact search query",
            Some(vec![0.1, 0.2, 0.3]),
            CacheFilterParams::default(),
            results.clone(),
        );

        // Exact match via get_exact
        let exact = cache.get_exact("exact search query", &CacheFilterParams::default());
        assert!(exact.is_some());
        assert_eq!(exact.unwrap()[0].memory.id, 42);

        let stats = cache.stats();
        assert_eq!(stats.exact_hits, 1);
        assert_eq!(stats.semantic_hits, 0);
        assert_eq!(stats.hits, 1);
    }

    #[test]
    fn test_get_semantic_similarity_threshold() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            similarity_threshold: 0.92,
            ..Default::default()
        });

        let stored_embedding = vec![1.0, 0.0, 0.0, 0.0];
        let results = vec![make_test_result(99, "semantic hit", 0.88)];

        cache.put(
            "original concept",
            Some(stored_embedding),
            CacheFilterParams::default(),
            results,
        );

        // Similar query embedding (cos sim ≈ 0.9998)
        let similar_embedding = vec![1.0, 0.01, 0.0, 0.0];
        let semantic = cache.get_semantic(&similar_embedding, &CacheFilterParams::default());
        assert!(semantic.is_some());
        assert_eq!(semantic.unwrap()[0].memory.id, 99);

        // Dissimilar query embedding (cos sim = 0.0)
        let dissimilar_embedding = vec![0.0, 1.0, 0.0, 0.0];
        let missed = cache.get_semantic(&dissimilar_embedding, &CacheFilterParams::default());
        assert!(missed.is_none());

        let stats = cache.stats();
        assert_eq!(stats.semantic_hits, 1);
        assert_eq!(stats.exact_hits, 0);
    }

    #[test]
    fn test_cache_filter_params_rerank_isolation() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let results1 = vec![make_test_result(1, "heuristic", 0.9)];
        let results2 = vec![make_test_result(2, "multi_signal", 0.95)];

        let filters1 = CacheFilterParams {
            rerank_strategy: Some("heuristic".to_string()),
            policy_rerank: false,
            ..Default::default()
        };
        let filters2 = CacheFilterParams {
            rerank_strategy: Some("multi_signal".to_string()),
            policy_rerank: true,
            ..Default::default()
        };

        cache.put("same query", None, filters1.clone(), results1);
        cache.put("same query", None, filters2.clone(), results2);

        let got1 = cache.get_exact("same query", &filters1);
        let got2 = cache.get_exact("same query", &filters2);

        assert!(got1.is_some());
        assert!(got2.is_some());
        assert_eq!(got1.unwrap()[0].memory.id, 1);
        assert_eq!(got2.unwrap()[0].memory.id, 2);
    }

    #[test]
    fn test_adaptive_threshold_bounds() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            similarity_threshold: 0.92,
            min_threshold: 0.85,
            max_threshold: 0.98,
            adaptive_enabled: true,
            ..Default::default()
        });

        let filters = CacheFilterParams::default();

        // 20 negative feedback adjustments should hit the 0.98 ceiling
        for _ in 0..20 {
            cache.record_feedback("query", &filters, false);
        }
        assert!((cache.current_threshold() - 0.98).abs() < 1e-4);

        // 30 positive feedback adjustments should hit the 0.85 floor
        for _ in 0..30 {
            cache.record_feedback("query", &filters, true);
        }
        assert!((cache.current_threshold() - 0.85).abs() < 1e-4);
    }

    #[test]
    fn cache_key_distinguishes_limit_and_other_shaping_options() {
        let base = CacheFilterParams::default();
        let key = |f: &CacheFilterParams| SearchResultCache::cache_key(1, f);
        let variants = [
            CacheFilterParams {
                limit: Some(1),
                ..base.clone()
            },
            CacheFilterParams {
                limit: Some(2),
                ..base.clone()
            },
            CacheFilterParams {
                min_score_bits: Some(0.5f32.to_bits()),
                ..base.clone()
            },
            CacheFilterParams {
                strategy: Some("Hybrid".into()),
                ..base.clone()
            },
            CacheFilterParams {
                scope: Some("\"global\"".into()),
                ..base.clone()
            },
            CacheFilterParams {
                workspaces: Some(vec!["a".into()]),
                ..base.clone()
            },
            CacheFilterParams {
                scope_path: Some("global/org:a".into()),
                ..base.clone()
            },
            CacheFilterParams {
                filter: Some("{}".into()),
                ..base.clone()
            },
        ];
        let mut keys: Vec<String> = variants.iter().map(key).collect();
        keys.push(key(&base));
        let unique: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len(), "every option must change the key");
    }

    const ROW_BYTES: usize = 4096;

    /// `rows` results of `ROW_BYTES` content each, with IDs from `first_id`.
    fn listing(first_id: i64, rows: i64) -> Vec<SearchResult> {
        (first_id..first_id + rows)
            .map(|id| make_test_result(id, &"x".repeat(ROW_BYTES), 0.9))
            .collect()
    }

    /// Estimated size of `listing(_, rows)` cached under the default filters.
    fn listing_bytes(rows: i64) -> usize {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let filters = CacheFilterParams::default();
        cache.put("probe", None, filters, listing(1, rows));
        cache.stats().bytes_used
    }

    /// The counter must equal what the entries really add up to.
    fn assert_accounted(cache: &SearchResultCache, step: &str) {
        let retained: usize = cache.entries.iter().map(|e| e.retained_bytes).sum();
        assert_eq!(cache.stats().bytes_used, retained, "{step}");
        assert!(retained <= cache.config.max_bytes, "{step}: over budget");
    }

    #[test]
    fn zero_entry_limit_disables_storage() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            max_entries: 0,
            ..Default::default()
        });
        cache.put(
            "disabled",
            None,
            CacheFilterParams::default(),
            listing(1, 1),
        );
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().bytes_used, 0);
    }

    #[test]
    fn byte_budget_bounds_what_distinct_listings_retain() {
        let one = listing_bytes(10);
        assert!(one > 10 * ROW_BYTES, "contents must be counted: {one}");
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            max_bytes: 3 * one,
            ..Default::default()
        });
        let filters = CacheFilterParams::default();

        for i in 0..10 {
            let query = format!("listing {i}");
            cache.put(&query, None, filters.clone(), listing(i * 10, 10));
            assert_accounted(&cache, &query);
        }

        let stats = cache.stats();
        assert_eq!(stats.entries, 3);
        assert_eq!(stats.bytes_used, 3 * one);
        assert_eq!(stats.evictions, 7);
        assert_eq!(stats.invalidations, 0);
        assert!(cache.get_exact("listing 6", &filters).is_none(), "oldest");
        for i in 7..10 {
            let query = format!("listing {i}");
            assert!(cache.get_exact(&query, &filters).is_some(), "{query}");
        }
    }

    #[test]
    fn estimate_counts_every_variable_sized_part() {
        const EXTRA: usize = 10_000;
        let size = |embedding, filters, result| {
            CachedSearchResult::new(1, embedding, filters, vec![result]).retained_bytes
        };
        let plain = || make_test_result(1, "small", 0.9);
        let no_filters = CacheFilterParams::default;
        let base = size(None, no_filters(), plain());
        let long = "y".repeat(EXTRA);

        let mut tagged = plain();
        tagged.memory.tags = vec![long.clone()];
        let mut nested = plain();
        nested.memory.metadata.insert(
            "outer".to_string(),
            serde_json::json!({"inner": [long.clone()]}),
        );
        let mut highlighted = plain();
        highlighted.match_info.highlights = vec![long.clone()];
        let filtered = CacheFilterParams {
            filter: Some(long),
            ..Default::default()
        };

        for (part, bytes) in [
            ("tags", size(None, no_filters(), tagged)),
            ("metadata", size(None, no_filters(), nested)),
            ("highlights", size(None, no_filters(), highlighted)),
            ("filter", size(None, filtered, plain())),
            (
                "embedding",
                size(Some(vec![0.0; EXTRA / 4]), no_filters(), plain()),
            ),
        ] {
            assert!(bytes >= base + EXTRA, "{part}: {bytes} vs {base}");
        }
    }

    #[test]
    fn every_removal_path_releases_its_bytes() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            max_entries: 3,
            ..Default::default()
        });
        let filters = CacheFilterParams::default();
        let in_workspace = CacheFilterParams {
            workspace: Some("other".to_string()),
            ..Default::default()
        };
        let put = |query: &str, first_id, rows| {
            cache.put(query, None, filters.clone(), listing(first_id, rows));
            assert_accounted(&cache, query);
        };

        put("a", 1, 5);
        let larger = cache.stats().bytes_used;
        put("a", 1, 2);
        assert_eq!(cache.stats().entries, 1, "replaced, not added");
        assert!(cache.stats().bytes_used < larger);
        assert_eq!(cache.stats().evictions, 0, "a replacement is no eviction");

        put("b", 10, 1);
        put("c", 20, 1);
        put("d", 30, 1);
        assert_eq!(cache.stats().entries, 3);
        assert_eq!(cache.stats().evictions, 1, "entry limit");

        cache.invalidate_for_memory(10);
        assert_accounted(&cache, "invalidate_for_memory");
        assert_eq!(cache.stats().entries, 2);

        cache.put("e", None, in_workspace, listing(40, 1));
        assert_eq!(cache.invalidate_for_workspace(None), 2);
        assert_accounted(&cache, "invalidate_for_workspace");
        assert_eq!(cache.stats().entries, 1);
        assert_eq!(cache.stats().invalidations, 3);

        assert_eq!(cache.clear(), 1);
        assert_eq!(cache.stats().bytes_used, 0);
    }

    #[test]
    fn expired_entries_release_their_bytes_without_counting_as_evictions() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            ttl_seconds: 0,
            ..Default::default()
        });
        let filters = CacheFilterParams::default();
        for query in ["read", "swept"] {
            cache.put(query, None, filters.clone(), listing(1, 1));
        }
        std::thread::sleep(Duration::from_millis(5));

        assert!(cache.get_exact("read", &filters).is_none());
        assert_eq!(cache.stats().entries, 1);
        assert_accounted(&cache, "expired on read");

        cache.remove_expired();
        let stats = cache.stats();
        assert_eq!((stats.entries, stats.bytes_used), (0, 0));
        assert_eq!((stats.evictions, stats.invalidations), (0, 0));
    }

    #[test]
    fn an_answer_larger_than_the_budget_is_not_cached_and_evicts_nothing_else() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            max_bytes: listing_bytes(4),
            ..Default::default()
        });
        let filters = CacheFilterParams::default();
        cache.put("kept", None, filters.clone(), listing(1, 1));
        cache.put("grows", None, filters.clone(), listing(10, 1));

        cache.put("grows", None, filters.clone(), listing(10, 5));

        // Serving the previous answer would be worse than a miss.
        assert!(cache.get_exact("grows", &filters).is_none());
        assert!(cache.get_exact("kept", &filters).is_some());
        assert_eq!(cache.stats().evictions, 0);
        assert_accounted(&cache, "oversized");
    }

    #[test]
    fn concurrent_changes_keep_the_byte_count_exact() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            max_bytes: listing_bytes(1) * 5,
            ..Default::default()
        });
        let filters = CacheFilterParams::default();

        std::thread::scope(|scope| {
            for worker in 0..4_i64 {
                let (cache, filters) = (&cache, &filters);
                scope.spawn(move || {
                    for i in 0..50_i64 {
                        // Shared between workers, so replacements race too.
                        let query = format!("query {}", i % 8);
                        cache.put(&query, None, filters.clone(), listing(i, 1));
                        assert!(cache.stats().bytes_used <= cache.config.max_bytes);
                        match (worker + i) % 10 {
                            0 => cache.invalidate_for_memory(i),
                            5 => cache.remove_expired(),
                            _ => {}
                        }
                    }
                });
            }
        });

        assert_accounted(&cache, "after the race");
        cache.clear();
        assert_eq!(cache.stats().bytes_used, 0);
    }

    #[test]
    fn an_adopted_listing_keeps_the_age_of_its_source_even_when_it_evicts_it() {
        let embedding = [1.0_f32, 0.0];
        let filters = CacheFilterParams::default();
        // Room for the source or its copy, but not for both.
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            max_bytes: listing_bytes(3) + ROW_BYTES,
            ..Default::default()
        });
        cache.put(
            "source",
            Some(embedding.to_vec()),
            filters.clone(),
            listing(1, 3),
        );
        let entry = |query: &str| {
            let key = SearchResultCache::cache_key(SearchResultCache::hash_query(query), &filters);
            let found = cache.entries.get(&key);
            found.map(|entry| Arc::clone(entry.value()))
        };
        let source = entry("source").expect("source entry");
        std::thread::sleep(Duration::from_millis(5));

        let page = cache.adopt_semantic("adopter", &embedding, &filters, 1);

        assert_eq!(page.expect("semantic hit").len(), 1);
        let adopted = entry("adopter").expect("adopted entry");
        assert_eq!(adopted.created_at, source.created_at);
        assert_eq!(adopted.results.len(), 3, "later pages need all of it");
        assert!(adopted.query_embedding.is_none(), "must not chain");
        assert!(entry("source").is_none(), "evicted to make room");
        assert_eq!(cache.stats().evictions, 1);
        assert_accounted(&cache, "adoption");
    }

    #[test]
    fn negative_feedback_drops_only_adopted_listings_with_the_same_workspace() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let embedding = [1.0_f32, 0.0];
        let base = CacheFilterParams {
            workspace: Some("ws1".to_string()),
            rerank_strategy: Some("Heuristic".to_string()),
            ..Default::default()
        };
        let same_workspace = [
            base.clone(),
            CacheFilterParams {
                limit: Some(5),
                strategy: Some("Hybrid".to_string()),
                rerank_strategy: None,
                policy_rerank: true,
                ..base.clone()
            },
            CacheFilterParams {
                tags: Some(vec!["tag".to_string()]),
                ..base.clone()
            },
            CacheFilterParams {
                filter: Some("{}".to_string()),
                ..base.clone()
            },
        ];
        let other_workspaces = [
            CacheFilterParams {
                workspace: Some("ws2".to_string()),
                ..base.clone()
            },
            CacheFilterParams {
                workspace: None,
                global: true,
                ..base.clone()
            },
        ];
        for (id, filters) in (1..).zip(same_workspace.iter().chain(&other_workspaces)) {
            let source = vec![make_test_result(id, "source", 0.9)];
            cache.put("source", Some(embedding.to_vec()), filters.clone(), source);
            for query in ["adopter", "bystander"] {
                let page = cache.adopt_semantic(query, &embedding, filters, 1);
                assert_eq!(page.expect("semantic hit")[0].memory.id, id);
            }
        }
        assert_eq!(cache.stats().entries, 18);

        cache.record_feedback("adopter", &base, true);
        assert_eq!(cache.stats().entries, 18, "positive feedback keeps all");

        cache.record_feedback("adopter", &base, false);
        for filters in &same_workspace {
            assert!(cache.get_exact("adopter", filters).is_none());
            assert!(cache.get_exact("source", filters).is_some());
            assert!(cache.get_exact("bystander", filters).is_some());
        }
        for filters in &other_workspaces {
            assert!(cache.get_exact("adopter", filters).is_some());
        }
        assert_eq!(cache.stats().invalidations, 4);
        assert_accounted(&cache, "negative feedback");

        // Repeating it must not spill over, and a query's own results stay.
        cache.record_feedback("adopter", &base, false);
        cache.record_feedback("source", &base, false);
        assert_eq!(cache.stats().entries, 14);
    }

    const SOURCE_EMBEDDING: [f32; 2] = [1.0, 0.0];

    fn workspace_filters(workspace: &str) -> CacheFilterParams {
        CacheFilterParams {
            workspace: Some(workspace.to_string()),
            ..Default::default()
        }
    }

    /// Cache a one-result listing that similar queries can adopt.
    fn put_source(cache: &SearchResultCache, query: &str, filters: &CacheFilterParams, id: i64) {
        let results = vec![make_test_result(id, "source", 0.9)];
        cache.put(
            query,
            Some(SOURCE_EMBEDDING.to_vec()),
            filters.clone(),
            results,
        );
    }

    /// Like [`put_source`], but created `age` ago.
    fn put_aged_source(
        cache: &SearchResultCache,
        query: &str,
        filters: &CacheFilterParams,
        id: i64,
        age: Duration,
    ) {
        let entry = CachedSearchResult {
            created_at: Instant::now().checked_sub(age).expect("representable age"),
            ..CachedSearchResult::new(
                SearchResultCache::hash_query(query),
                Some(SOURCE_EMBEDDING.to_vec()),
                filters.clone(),
                vec![make_test_result(id, "source", 0.9)],
            )
        };
        cache.store(&mut cache.ledger.lock().retained_bytes, entry);
    }

    /// ID of the first result that `query` adopts, if it adopts any.
    fn adopt(
        cache: &SearchResultCache,
        query: &str,
        embedding: &[f32],
        filters: &CacheFilterParams,
    ) -> Option<i64> {
        cache
            .adopt_semantic(query, embedding, filters, 1)
            .map(|page| page[0].memory.id)
    }

    fn rejection_count(cache: &SearchResultCache) -> usize {
        cache.ledger.lock().rejections.0.len()
    }

    #[test]
    fn a_rejected_listing_is_not_adopted_again_however_similar_the_query_is() {
        for similarity in [0.97_f32, 1.0] {
            let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
            let filters = workspace_filters("ws1");
            let near = [similarity, (1.0 - similarity * similarity).sqrt()];
            put_source(&cache, "a", &filters, 1);
            assert_eq!(adopt(&cache, "b", &near, &filters), Some(1));

            cache.record_feedback("b", &filters, false);
            assert!(similarity > cache.current_threshold(), "still a match");
            assert_eq!(adopt(&cache, "b", &near, &filters), None, "{similarity}");
            assert!(cache.get("b", Some(&near), &filters).is_none());

            // The same listing under another query is no way around it.
            assert_eq!(adopt(&cache, "c", &near, &filters), Some(1));
            put_source(&cache, "twin", &filters, 1);
            assert_eq!(adopt(&cache, " B ", &near, &filters), None);

            // The new listing is served, and losing it does not lift the block.
            let own = vec![make_test_result(2, "own", 0.9)];
            cache.put("b", Some(near.to_vec()), filters.clone(), own);
            let served = cache.get_exact("b", &filters).expect("own listing");
            assert_eq!(served[0].memory.id, 2);
            cache.invalidate_for_memory(2);
            assert!(cache.get_exact("b", &filters).is_none());
            assert_eq!(adopt(&cache, "b", &near, &filters), None);

            assert!(cache.get_exact("a", &filters).is_some());
            assert_accounted(&cache, "rejection");
        }
    }

    #[test]
    fn a_rejection_ends_when_the_rejected_listing_would_have_expired() {
        let mut cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let filters = workspace_filters("ws1");
        put_aged_source(&cache, "a", &filters, 1, Duration::from_secs(100));
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
        cache.record_feedback("b", &filters, false);

        // A newer source does not prolong or shorten it, nor does new feedback.
        put_source(&cache, "a", &filters, 1);
        cache.record_feedback("b", &filters, false);
        cache.remove_expired();
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), None);

        // Now the rejected listing is past its TTL. One counted from the
        // feedback would still be running, like the one of the newer source.
        cache.config.ttl_seconds = 60;
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
        assert_eq!(rejection_count(&cache), 1);
        cache.remove_expired();
        assert_eq!(rejection_count(&cache), 0);
    }

    #[test]
    fn a_rejection_spares_other_workspaces_and_filters() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let rejected = workspace_filters("ws1");
        let others = [
            workspace_filters("ws2"),
            CacheFilterParams {
                tags: Some(vec!["tag".to_string()]),
                ..rejected.clone()
            },
        ];
        for (id, filters) in (1..).zip(std::iter::once(&rejected).chain(&others)) {
            put_source(&cache, "a", filters, id);
        }
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &rejected), Some(1));

        cache.record_feedback("b", &rejected, false);

        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &rejected), None);
        let resized = CacheFilterParams {
            limit: Some(10),
            ..rejected.clone()
        };
        put_source(&cache, "a", &resized, 4);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &resized), None);
        for (id, filters) in (2..).zip(&others) {
            assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, filters), Some(id));
        }
    }

    fn adoption_count(cache: &SearchResultCache) -> usize {
        cache.ledger.lock().adoptions.0.len()
    }

    /// `b` adopted from `a`, and its copy is gone: feedback must still reject it.
    fn assert_late_feedback_rejects(cache: &SearchResultCache, how: &str) {
        let filters = workspace_filters("ws1");
        assert!(cache.get_exact("b", &filters).is_none(), "{how}");
        assert_eq!(rejection_count(cache), 0, "{how}");

        cache.record_feedback("b", &filters, false);

        assert_eq!((rejection_count(cache), adoption_count(cache)), (1, 0));
        put_source(cache, "a", &filters, 1);
        assert_eq!(adopt(cache, "b", &SOURCE_EMBEDDING, &filters), None);
        assert!(cache.get("b", Some(&SOURCE_EMBEDDING), &filters).is_none());
        assert_eq!(adopt(cache, "c", &SOURCE_EMBEDDING, &filters), Some(1));
        assert_accounted(cache, how);
    }

    #[test]
    fn late_feedback_rejects_an_adoption_that_an_invalidation_dropped() {
        let filters = workspace_filters("ws1");
        let invalidations: [(&str, fn(&SearchResultCache)); 3] = [
            ("workspace", |cache| {
                assert_eq!(cache.invalidate_for_workspace(Some("ws1")), 2);
            }),
            ("memory", |cache| cache.invalidate_for_memory(1)),
            ("all", |cache| assert_eq!(cache.invalidate_all(), 2)),
        ];
        for (how, invalidate) in invalidations {
            let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
            put_source(&cache, "a", &filters, 1);
            assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
            invalidate(&cache);
            assert_late_feedback_rejects(&cache, how);
        }
    }

    #[test]
    fn late_feedback_rejects_an_adoption_that_a_peer_commit_dropped() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().join("peer.db");
        let ours = rusqlite::Connection::open(&path).expect("our connection");
        let peer = rusqlite::Connection::open(&path).expect("peer connection");
        peer.execute_batch("CREATE TABLE writes (id INTEGER)")
            .expect("schema");
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let filters = workspace_filters("ws1");
        cache.observe_peer_commits(&ours).expect("data version");
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
        cache.observe_peer_commits(&ours).expect("data version");
        assert_eq!(cache.stats().entries, 2, "nothing was committed yet");

        peer.execute_batch("INSERT INTO writes VALUES (1)")
            .expect("peer commit");
        cache.observe_peer_commits(&ours).expect("data version");

        assert_eq!(cache.stats().entries, 0);
        assert_late_feedback_rejects(&cache, "peer commit");
    }

    #[test]
    fn late_feedback_rejects_an_adoption_that_the_byte_budget_evicted() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            max_bytes: listing_bytes(4),
            ..Default::default()
        });
        let filters = workspace_filters("ws1");
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
        assert_eq!(cache.stats().entries, 2);

        // Takes the whole budget.
        cache.put("big", None, CacheFilterParams::default(), listing(10, 4));

        let stats = cache.stats();
        assert_eq!((stats.entries, stats.evictions), (1, 2));
        assert_late_feedback_rejects(&cache, "eviction");
    }

    #[test]
    fn a_late_rejection_still_ends_with_the_original_listing() {
        let aged_adoption = || {
            let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
            let filters = workspace_filters("ws1");
            put_aged_source(&cache, "a", &filters, 1, Duration::from_secs(100));
            assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
            assert_eq!(cache.invalidate_all(), 2);
            put_source(&cache, "a", &filters, 1);
            (cache, filters)
        };

        let (mut cache, filters) = aged_adoption();
        cache.record_feedback("b", &filters, false);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), None);
        // Counted from the adoption or the feedback, it would still be running.
        cache.config.ttl_seconds = 60;
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));

        // Feedback after the expiry has nothing left to reject.
        let (mut cache, filters) = aged_adoption();
        cache.config.ttl_seconds = 60;
        cache.record_feedback("b", &filters, false);
        assert_eq!((rejection_count(&cache), adoption_count(&cache)), (0, 0));
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));

        // Without feedback, the sweep forgets the adoption at the same time.
        let (mut cache, _) = aged_adoption();
        cache.remove_expired();
        assert_eq!(adoption_count(&cache), 1);
        cache.config.ttl_seconds = 60;
        cache.remove_expired();
        assert_eq!(adoption_count(&cache), 0);
    }

    #[test]
    fn late_feedback_rejects_only_what_the_query_adopted_in_that_workspace() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let base = workspace_filters("ws1");
        let tagged = |tag: &str| CacheFilterParams {
            tags: Some(vec![tag.to_string()]),
            ..base.clone()
        };
        let global = CacheFilterParams {
            global: true,
            ..Default::default()
        };
        let adopted = [base.clone(), tagged("adopted")];
        let elsewhere = [workspace_filters("ws2"), global];
        let never_adopted = tagged("never adopted");
        let put_sources = || {
            for filters in adopted.iter().chain(&elsewhere) {
                put_source(&cache, "a", filters, 1);
            }
            put_source(&cache, "a", &never_adopted, 1);
        };
        put_sources();
        for filters in adopted.iter().chain(&elsewhere) {
            for query in ["b", "bystander"] {
                let page = adopt(&cache, query, &SOURCE_EMBEDDING, filters);
                assert_eq!(page, Some(1), "{query}: {filters:?}");
            }
        }
        cache.invalidate_all();
        put_sources();

        // Positive feedback rejects nothing and leaves later feedback its target.
        cache.record_feedback("b", &base, true);
        assert_eq!((rejection_count(&cache), adoption_count(&cache)), (0, 8));
        cache.record_feedback("b", &base, false);
        assert_eq!((rejection_count(&cache), adoption_count(&cache)), (2, 6));

        for filters in &adopted {
            assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, filters), None);
            let bystander = adopt(&cache, "bystander", &SOURCE_EMBEDDING, filters);
            assert_eq!(bystander, Some(1), "{filters:?}");
        }
        for filters in elsewhere.iter().chain([&never_adopted]) {
            let page = adopt(&cache, "b", &SOURCE_EMBEDDING, filters);
            assert_eq!(page, Some(1), "{filters:?}");
        }
    }

    #[test]
    fn remembered_adoptions_are_bounded_and_the_first_to_expire_goes_first() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            // Eviction must not take the source.
            max_entries: 2 * MAX_SERVED_ADOPTIONS,
            ..Default::default()
        });
        let filters = workspace_filters("ws1");
        let serve = |query: &str, filters: &CacheFilterParams| {
            let page = adopt(&cache, query, &SOURCE_EMBEDDING, filters);
            assert_eq!(page, Some(1), "{query}");
        };
        put_aged_source(&cache, "a", &filters, 1, Duration::from_secs(10));
        serve("oldest", &filters);
        put_source(&cache, "a", &filters, 1);
        for i in 1..MAX_SERVED_ADOPTIONS {
            serve(&format!("query {i}"), &filters);
        }
        assert_eq!(adoption_count(&cache), MAX_SERVED_ADOPTIONS);

        // Another page size is no new record, so it displaces nothing.
        let resized = CacheFilterParams {
            limit: Some(5),
            ..filters.clone()
        };
        put_source(&cache, "a", &resized, 1);
        serve("query 1", &resized);
        let remembers_oldest = || {
            let query_hash = SearchResultCache::hash_query("oldest");
            let key = SearchResultCache::rejection_key(query_hash, &filters);
            cache.ledger.lock().adoptions.0.contains_key(&key)
        };
        assert!(remembers_oldest());

        let long_query = "one more ".repeat(1000);
        serve(&long_query, &filters);
        assert_eq!(adoption_count(&cache), MAX_SERVED_ADOPTIONS);
        assert!(!remembers_oldest());
        let hashed = |key: &String| key.len() == 16;
        assert!(cache.ledger.lock().adoptions.0.keys().all(hashed));

        cache.invalidate_all();
        cache.record_feedback("oldest", &filters, false);
        assert_eq!(rejection_count(&cache), 0, "forgotten");
        cache.record_feedback("query 1", &filters, false);
        cache.record_feedback(&long_query, &filters, false);
        assert_eq!(rejection_count(&cache), 2);
    }

    #[test]
    fn a_concurrent_invalidation_never_loses_late_feedback() {
        const INVALIDATIONS: usize = 200;
        let filters = workspace_filters("ws1");
        for round in 0..20 {
            let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
            // Held while the other thread may not adopt `b`.
            let adopting_b = Mutex::new(());
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    for _ in 0..INVALIDATIONS {
                        cache.invalidate_all();
                    }
                });
                scope.spawn(|| {
                    for _ in 0..50 {
                        put_source(&cache, "a", &filters, 1);
                        // Not held back, so adoptions race with the feedback too.
                        adopt(&cache, "c", &SOURCE_EMBEDDING, &filters);
                        let _turn = adopting_b.lock();
                        adopt(&cache, "b", &SOURCE_EMBEDDING, &filters);
                    }
                });
                scope.spawn(|| {
                    // Nothing is rejected yet, and each invalidation can take the
                    // source from one attempt at most, so one of these succeeds.
                    let served = (0..=INVALIDATIONS).any(|_| {
                        put_source(&cache, "a", &filters, 1);
                        adopt(&cache, "b", &SOURCE_EMBEDDING, &filters).is_some()
                    });
                    assert!(served, "round {round}");
                    {
                        // No copy of `b` is left, so only the record of the served
                        // adoption can tell the feedback what to reject.
                        let _turn = adopting_b.lock();
                        cache.invalidate_all();
                        assert!(cache.get_exact("b", &filters).is_none(), "round {round}");
                        cache.record_feedback("b", &filters, false);
                    }
                    for _ in 0..50 {
                        put_source(&cache, "a", &filters, 1);
                        let page = adopt(&cache, "b", &SOURCE_EMBEDDING, &filters);
                        assert_eq!(page, None, "round {round}");
                    }
                });
            });
            assert!(cache.get_exact("b", &filters).is_none(), "round {round}");
            // Now no invalidation can hide a missing rejection by taking the source.
            put_source(&cache, "a", &filters, 1);
            let page = adopt(&cache, "b", &SOURCE_EMBEDDING, &filters);
            assert_eq!(page, None, "round {round}");
            assert_accounted(&cache, "after the race");
        }
    }

    /// Unlike in the test above, nothing holds adoptions of `b` back while the
    /// feedback is given. Every adopter is known to adopt `b` again between the
    /// invalidation and the feedback, and goes on until the feedback is over.
    #[test]
    fn late_feedback_holds_against_concurrent_adoptions_of_the_same_query() {
        use std::sync::mpsc;

        const ADOPTERS: usize = 3;
        /// Limit of each wait. A panic elsewhere closes the channel and ends it early.
        const PATIENCE: Duration = Duration::from_secs(10);
        let filters = workspace_filters("ws1");
        let elsewhere = workspace_filters("ws2");
        for round in 0..100 {
            let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
            put_source(&cache, "a", &filters, 1);
            put_source(&cache, "a", &elsewhere, 2);
            // Served as well, but not what the feedback is about.
            assert_eq!(adopt(&cache, "c", &SOURCE_EMBEDDING, &filters), Some(1));
            assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &elsewhere), Some(2));
            std::thread::scope(|scope| {
                let mut adopters = Vec::new();
                for _ in 0..ADOPTERS {
                    let (report, reports) = mpsc::channel();
                    let (signal, signals) = mpsc::channel();
                    let (cache, filters) = (&cache, &filters);
                    scope.spawn(move || {
                        let adopt_b = || adopt(cache, "b", &SOURCE_EMBEDDING, filters);
                        report.send(adopt_b()).expect("report before the race");
                        signals.recv_timeout(PATIENCE).expect("no race");
                        report.send(adopt_b()).expect("report in the race");

                        let deadline = Instant::now() + PATIENCE;
                        loop {
                            // At least once, and in no set order with the feedback.
                            adopt_b();
                            let signal = signals.try_recv();
                            if signal.is_ok() {
                                break;
                            }
                            assert_eq!(signal, Err(mpsc::TryRecvError::Empty), "no feedback");
                            assert!(Instant::now() < deadline, "no feedback in time");
                        }
                        assert_eq!(adopt_b(), None, "round {round}");
                    });
                    adopters.push((reports, signal));
                }
                let assert_all_adopted = |id: i64| {
                    for (reports, _) in &adopters {
                        let page = reports.recv_timeout(PATIENCE);
                        assert_eq!(page, Ok(Some(id)), "round {round}");
                    }
                };
                let signal_all = || {
                    for (_, signal) in &adopters {
                        signal.send(()).expect("an adopter is gone");
                    }
                };

                assert_all_adopted(1);
                // They all wait now, so both sources and all three copies go.
                assert_eq!(cache.invalidate_all(), 5, "round {round}");
                // A new ID, which no adoption before the invalidation can report.
                put_source(&cache, "a", &filters, 3);
                put_source(&cache, "a", &elsewhere, 2);
                signal_all();
                assert_all_adopted(3);
                // They do not wait for this, but keep adopting until the signal.
                cache.record_feedback("b", &filters, false);
                signal_all();
            });

            // Nothing was invalidated since, so a copy that got past the feedback
            // would still be here, and so would the record of its adoption.
            assert!(cache.get_exact("b", &filters).is_none(), "round {round}");
            let counts = (rejection_count(&cache), adoption_count(&cache));
            assert_eq!(counts, (1, 2), "round {round}");

            // Only `b` in `ws1` is refused. The sources stayed in place all along.
            assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), None);
            assert_eq!(adopt(&cache, "c", &SOURCE_EMBEDDING, &filters), Some(3));
            assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &elsewhere), Some(2));
            assert_accounted(&cache, "after the race");
        }
    }

    #[test]
    fn clear_also_forgets_served_adoptions() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let filters = workspace_filters("ws1");
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));

        assert_eq!(cache.clear(), 2);

        assert_eq!(adoption_count(&cache), 0);
        cache.record_feedback("b", &filters, false);
        assert_eq!(rejection_count(&cache), 0);
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
    }

    /// Covers the cache's own operations. Which one a handler calls is up to it.
    #[test]
    fn invalidations_keep_rejections_and_clear_forgets_them() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let filters = workspace_filters("ws1");
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
        cache.record_feedback("b", &filters, false);

        assert_eq!(cache.invalidate_for_workspace(Some("ws1")), 1);
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), None);

        // The first observation always counts as a change.
        let conn = rusqlite::Connection::open_in_memory().expect("in-memory database");
        cache.observe_peer_commits(&conn).expect("data version");
        let stats = cache.stats();
        assert_eq!((stats.entries, stats.bytes_used), (0, 0));
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), None);

        let invalidations = cache.stats().invalidations;
        assert_eq!(cache.invalidate_all(), 1);
        let stats = cache.stats();
        assert_eq!((stats.entries, stats.bytes_used), (0, 0));
        assert_eq!(stats.invalidations, invalidations + 1);
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), None);

        cache.clear();
        assert_eq!(rejection_count(&cache), 0);
        put_source(&cache, "a", &filters, 1);
        assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
    }

    #[test]
    fn remembered_rejections_are_bounded_and_the_first_to_expire_goes_first() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let filters = workspace_filters("ws1");
        let reject = |query: &str| {
            let adopted = adopt(&cache, query, &SOURCE_EMBEDDING, &filters);
            assert_eq!(adopted, Some(1), "{query}");
            cache.record_feedback(query, &filters, false);
        };
        put_aged_source(&cache, "a", &filters, 1, Duration::from_secs(10));
        reject("oldest");
        put_source(&cache, "a", &filters, 1);

        for i in 1..MAX_REJECTIONS {
            reject(&format!("query {i}"));
        }
        assert_eq!(rejection_count(&cache), MAX_REJECTIONS);
        let blocked = |query: &str| adopt(&cache, query, &SOURCE_EMBEDDING, &filters).is_none();
        assert!(blocked("oldest"));

        reject("one more");
        assert_eq!(rejection_count(&cache), MAX_REJECTIONS);
        assert!(!blocked("oldest"));
        assert!(blocked("query 1") && blocked("one more"));
        assert_accounted(&cache, "many rejections");
    }

    /// Both histories, given the same records, because they share the rule for
    /// which ones to keep.
    #[derive(Default)]
    struct Histories {
        rejections: Rejections,
        adoptions: ServedAdoptions,
    }

    impl Histories {
        const LIMIT: u64 = MAX_REJECTIONS as u64;

        /// Full, with record `i` created at `created_at(i)`.
        fn full(created_at: impl Fn(u64) -> Instant) -> Self {
            assert_eq!(MAX_REJECTIONS, MAX_SERVED_ADOPTIONS);
            let mut histories = Self::default();
            for i in 0..Self::LIMIT {
                histories.insert(&Self::key(i), created_at(i));
            }
            histories.assert_full();
            histories
        }

        /// Sorts like `i`.
        fn key(i: u64) -> String {
            format!("{i:04}")
        }

        fn insert(&mut self, key: &str, created_at: Instant) {
            self.rejections.insert(key.to_string(), created_at);
            let served = ServedAdoption {
                feedback_key: 0,
                created_at,
            };
            self.adoptions.insert(key.to_string(), served);
        }

        fn created_at(&self, key: &str) -> Option<Instant> {
            let rejected = self.rejections.0.get(key).map(|known| known.0);
            let adopted = self.adoptions.0.get(key).map(|known| known.0.created_at);
            assert_eq!(rejected, adopted, "{key}");
            rejected
        }

        fn assert_full(&self) {
            assert_eq!(self.rejections.0.len(), MAX_REJECTIONS);
            assert_eq!(self.adoptions.0.len(), MAX_SERVED_ADOPTIONS);
        }
    }

    #[test]
    fn a_full_history_drops_whichever_record_expires_first_even_the_new_one() {
        let base = Instant::now();
        let at = |secs: u64| base + Duration::from_secs(secs);
        let mut histories = Histories::full(|i| at(100 + i));

        // Expires before all others, so it does not get in.
        histories.insert("late", at(99));
        histories.assert_full();
        assert_eq!(histories.created_at("late"), None);
        assert_eq!(histories.created_at("0000"), Some(at(100)));

        // Only the first to expire makes room for one between the others.
        histories.insert("between", at(101));
        histories.assert_full();
        assert_eq!(histories.created_at("between"), Some(at(101)));
        assert_eq!(histories.created_at("0000"), None);
        assert_eq!(histories.created_at("0001"), Some(at(101)));
    }

    #[test]
    fn a_full_history_prefers_the_new_record_on_a_tie() {
        let base = Instant::now();
        let mut histories = Histories::full(|_| base);

        histories.insert("new", base);

        histories.assert_full();
        assert_eq!(histories.created_at("new"), Some(base));
        assert_eq!(histories.created_at("0000"), None);
        assert_eq!(histories.created_at("0001"), Some(base));
    }

    #[test]
    fn a_new_record_with_the_smallest_key_outlives_older_tied_ones() {
        let base = Instant::now();
        let mut histories = Histories::full(|_| base);

        // Sorts before all digits.
        histories.insert("-", base);
        histories.insert("new", base);

        histories.assert_full();
        assert_eq!(histories.created_at("-"), Some(base));
        assert_eq!(histories.created_at("new"), Some(base));
        assert_eq!(histories.created_at("0000"), None);
        assert_eq!(histories.created_at("0001"), None);
        assert_eq!(histories.created_at("0002"), Some(base));
    }

    #[test]
    fn tied_records_leave_a_full_history_in_order_of_registration() {
        let base = Instant::now();
        let mut histories = Histories::full(|_| base);
        // Each key sorts before all earlier ones, so the smallest is always the newest.
        let newcomers = (0..2 * Histories::LIMIT)
            .rev()
            .map(|i| format!("-{}", Histories::key(i)));
        let registered: Vec<String> = (0..Histories::LIMIT)
            .map(Histories::key)
            .chain(newcomers)
            .collect();

        // The second half of the newcomers displaces the first half.
        for (first, new) in registered.iter().zip(&registered[MAX_REJECTIONS..]) {
            assert_eq!(histories.created_at(first), Some(base), "{first}");
            histories.insert(new, base);
            histories.assert_full();
            assert_eq!(histories.created_at(first), None, "{first}");
            assert_eq!(histories.created_at(new), Some(base), "{new}");
        }
    }

    #[test]
    fn an_update_that_prolongs_nothing_keeps_the_place_among_tied_records() {
        let base = Instant::now();
        let at = |secs: u64| base + Duration::from_secs(secs);
        let mut histories = Histories::full(|_| at(100));

        histories.insert("0000", at(100));
        histories.insert("0000", at(1));
        histories.assert_full();
        assert_eq!(histories.created_at("0000"), Some(at(100)));

        histories.insert("new", at(100));
        histories.assert_full();
        assert_eq!(histories.created_at("0000"), None);
        assert_eq!(histories.created_at("0001"), Some(at(100)));
    }

    #[test]
    fn a_prolonged_record_goes_after_those_already_tied_at_its_new_time() {
        let base = Instant::now();
        let at = |secs: u64| base + Duration::from_secs(secs);
        let mut histories = Histories::full(|i| at(if i == 0 { 100 } else { 200 }));

        histories.insert("0000", at(200));
        histories.assert_full();

        // All others had that time before it.
        for i in 1..Histories::LIMIT {
            histories.insert(&format!("new {i}"), at(200));
            histories.assert_full();
            assert_eq!(histories.created_at(&Histories::key(i)), None);
            assert_eq!(histories.created_at("0000"), Some(at(200)), "record {i}");
        }

        // These newcomers got it later.
        histories.insert("last", at(200));
        histories.assert_full();
        assert_eq!(histories.created_at("0000"), None);
        assert_eq!(histories.created_at("new 1"), Some(at(200)));
    }

    #[test]
    fn updating_a_record_of_a_full_history_displaces_nothing() {
        let base = Instant::now();
        let at = |secs: u64| base + Duration::from_secs(secs);
        let mut histories = Histories::full(|i| at(100 + i));

        // An older listing does not shorten the record, not even the first to expire.
        histories.insert("0000", at(1));
        histories.assert_full();
        assert_eq!(histories.created_at("0000"), Some(at(100)));

        // A newer one prolongs it, so the next record is the first to expire.
        histories.insert("0000", at(9000));
        histories.assert_full();
        assert_eq!(histories.created_at("0001"), Some(at(101)));
        histories.insert("new", at(8000));
        histories.assert_full();
        assert_eq!(histories.created_at("0000"), Some(at(9000)));
        assert_eq!(histories.created_at("0001"), None);
    }

    #[test]
    fn a_history_keeps_the_last_to_expire_in_any_order_of_arrival() {
        let base = Instant::now();
        let at = |secs: u64| base + Duration::from_secs(secs);
        let total = 2 * Histories::LIMIT;
        // An odd step visits every record once, because `total` is a power of two.
        for step in [1, total - 1, 777] {
            let mut histories = Histories::default();
            for i in (0..total).map(|n| n * step % total) {
                histories.insert(&Histories::key(i), at(i));
            }
            histories.assert_full();
            for i in 0..total {
                let expected = (i >= Histories::LIMIT).then(|| at(i));
                let kept = histories.created_at(&Histories::key(i));
                assert_eq!(kept, expected, "step {step}, record {i}");
            }
        }
    }

    #[test]
    fn late_feedback_on_an_old_listing_displaces_no_longer_lasting_rejection() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
        let filters = workspace_filters("ws1");
        let adopted = |query: &str| adopt(&cache, query, &SOURCE_EMBEDDING, &filters);
        put_aged_source(&cache, "a", &filters, 1, Duration::from_secs(100));
        assert_eq!(adopted("late"), Some(1));
        put_source(&cache, "a", &filters, 1);
        for i in 0..MAX_REJECTIONS {
            let query = format!("query {i}");
            assert_eq!(adopted(&query), Some(1), "{query}");
            cache.record_feedback(&query, &filters, false);
        }
        assert_eq!(rejection_count(&cache), MAX_REJECTIONS);
        cache.invalidate_all();
        assert_eq!(adoption_count(&cache), 1, "only the late one is left");

        cache.record_feedback("late", &filters, false);

        assert_eq!(rejection_count(&cache), MAX_REJECTIONS);
        put_source(&cache, "a", &filters, 1);
        for i in 0..MAX_REJECTIONS {
            let query = format!("query {i}");
            assert_eq!(adopted(&query), None, "{query}");
        }
        assert_eq!(adopted("late"), Some(1));
    }

    #[test]
    fn adopting_an_old_listing_displaces_no_longer_lasting_adoption() {
        let cache = SearchResultCache::new(AdaptiveCacheConfig {
            // Eviction must not take the source.
            max_entries: 2 * MAX_SERVED_ADOPTIONS,
            ..Default::default()
        });
        let filters = workspace_filters("ws1");
        let adopted = |query: &str| adopt(&cache, query, &SOURCE_EMBEDDING, &filters);
        let remembered = |query: &str| {
            let query_hash = SearchResultCache::hash_query(query);
            let key = SearchResultCache::rejection_key(query_hash, &filters);
            cache.ledger.lock().adoptions.0.contains_key(&key)
        };
        put_source(&cache, "a", &filters, 1);
        for i in 0..MAX_SERVED_ADOPTIONS {
            let query = format!("query {i}");
            assert_eq!(adopted(&query), Some(1), "{query}");
        }
        put_aged_source(&cache, "a", &filters, 1, Duration::from_secs(100));

        for query in ["cached", "dropped"] {
            assert_eq!(adopted(query), Some(1), "{query}: still served");
            assert!(!remembered(query), "{query}");
        }
        for i in 0..MAX_SERVED_ADOPTIONS {
            assert!(remembered(&format!("query {i}")), "query {i}");
        }

        // Feedback still finds the copy itself, as long as it is cached.
        cache.record_feedback("cached", &filters, false);
        assert_eq!(rejection_count(&cache), 1);
        cache.invalidate_all();
        cache.record_feedback("dropped", &filters, false);
        assert_eq!(rejection_count(&cache), 1);
        cache.record_feedback("query 0", &filters, false);
        assert_eq!(rejection_count(&cache), 2);
    }

    #[test]
    fn a_concurrent_adoption_never_brings_a_rejected_listing_back() {
        let filters = workspace_filters("ws1");
        for round in 0..50 {
            let cache = SearchResultCache::new(AdaptiveCacheConfig::default());
            put_source(&cache, "a", &filters, 1);
            std::thread::scope(|scope| {
                for _ in 0..3 {
                    scope.spawn(|| {
                        for _ in 0..50 {
                            adopt(&cache, "b", &SOURCE_EMBEDDING, &filters);
                        }
                    });
                }
                scope.spawn(|| {
                    assert_eq!(adopt(&cache, "b", &SOURCE_EMBEDDING, &filters), Some(1));
                    cache.record_feedback("b", &filters, false);
                    for _ in 0..50 {
                        assert!(cache.get_exact("b", &filters).is_none(), "round {round}");
                    }
                });
            });
            assert!(cache.get_exact("b", &filters).is_none(), "round {round}");
            assert_accounted(&cache, "after the race");
        }
    }
}
