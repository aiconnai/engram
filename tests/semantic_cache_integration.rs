//! Integration tests for Two-Tier Semantic Query Caching in MCP search handlers.
//!
//! Tests exact query short-circuiting, semantic cosine similarity matching,
//! cache invalidation on memory updates/deletions, and cache management tools.
//!
//! Run with: cargo test --test semantic_cache_integration

use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{json, Value};

use engram::auth::{PermissionSet, TokenClaims, TransportPrincipal, UserId};
use engram::embedding::{create_embedder, Embedder, EmbeddingCache};
use engram::mcp::handlers::{self, memory_crud, retrieval, search};
use engram::search::{
    AdaptiveCacheConfig, CacheFilterParams, FuzzyEngine, SearchConfig, SearchResultCache,
};
use engram::storage::Storage;
use engram::types::EmbeddingConfig;

fn test_ctx() -> handlers::HandlerContext {
    let storage = Storage::open_in_memory().expect("in-memory storage");
    let embedder = create_embedder(&EmbeddingConfig::default()).expect("tfidf embedder");
    handlers::HandlerContext {
        storage,
        embedder: embedder.clone(),
        fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
        search_config: SearchConfig::default(),
        realtime: None,
        embedding_cache: Arc::new(EmbeddingCache::default()),
        search_cache: Arc::new(SearchResultCache::new(AdaptiveCacheConfig {
            similarity_threshold: 0.90,
            ..Default::default()
        })),
        hnsw_index: Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
            engram::search::HnswConfig::new(
                embedder.dimensions(),
                engram::search::VectorMetric::Cosine,
            ),
        ))),
        #[cfg(feature = "meilisearch")]
        meili: None,
        #[cfg(feature = "meilisearch")]
        meili_indexer: None,
        #[cfg(feature = "meilisearch")]
        meili_sync_interval: 60,
        #[cfg(feature = "langfuse")]
        langfuse_runtime: Arc::new(tokio::runtime::Runtime::new().expect("langfuse runtime")),
        progress_reporter: None,
        principal: None,
    }
}

fn create_sample_memory(ctx: &handlers::HandlerContext, content: &str, tag: &str) -> i64 {
    let input = json!({
        "content": content,
        "memory_type": "note",
        "tags": [tag],
        "importance": 0.8,
        "workspace": "default"
    });
    let result = memory_crud::memory_create(ctx, input);
    result["id"].as_i64().expect("memory id")
}

#[test]
fn test_exact_query_cache_hit_tier() {
    let ctx = test_ctx();
    create_sample_memory(
        &ctx,
        "Rust tokio broadcast channels handle slow consumers via RecvError::Lagged",
        "rust",
    );

    let query_params = json!({
        "query": "Rust tokio broadcast channels",
        "workspace": "default"
    });

    // 1st search: Cache Miss -> Hybrid search executes
    let res1 = search::memory_search(&ctx, query_params.clone());
    let results1 = res1.as_array().expect("results array");
    assert!(!results1.is_empty());

    let stats_after_first = ctx.search_cache.stats();
    assert_eq!(stats_after_first.exact_hits, 0);
    assert_eq!(stats_after_first.entries, 1);

    // 2nd search with identical query: Exact Cache Hit (Tier 1)
    let res2 = search::memory_search(&ctx, query_params);
    let results2 = res2.as_array().expect("results array");
    assert_eq!(results1.len(), results2.len());

    let stats_after_second = ctx.search_cache.stats();
    assert_eq!(stats_after_second.exact_hits, 1);
    assert_eq!(stats_after_second.hits, 1);
}

#[test]
fn test_semantic_query_cache_hit_tier() {
    let ctx = test_ctx();
    create_sample_memory(
        &ctx,
        "PostgreSQL connection pooling architecture using pgbouncer and keepalive settings",
        "database",
    );

    // Initial search caches the results under the query embedding
    let initial_query = json!({
        "query": "PostgreSQL connection pooling architecture",
        "workspace": "default"
    });
    let res1 = search::memory_search(&ctx, initial_query);
    assert!(res1.as_array().is_some());

    // Search with identical embedding via manual put with similar embedding
    let query_emb = ctx
        .embedder
        .embed("PostgreSQL connection pooling architecture")
        .expect("embedding");

    // Slightly perturb embedding
    let mut similar_emb = query_emb.clone();
    if !similar_emb.is_empty() {
        similar_emb[0] += 0.001;
    }

    // Direct semantic lookup in cache
    let filters = engram::search::CacheFilterParams {
        workspace: Some("default".to_string()),
        rerank_strategy: Some("Heuristic".to_string()),
        ..Default::default()
    };
    let semantic_hit = ctx.search_cache.get_semantic(&similar_emb, &filters);
    assert!(semantic_hit.is_some());

    let stats = ctx.search_cache.stats();
    assert_eq!(stats.semantic_hits, 1);
}

#[test]
fn test_cache_invalidation_on_memory_crud() {
    let ctx = test_ctx();
    let mem_id = create_sample_memory(
        &ctx,
        "Cache invalidation must purge stale search query results on memory mutations",
        "caching",
    );

    let query_params = json!({
        "query": "Cache invalidation must purge stale results",
        "workspace": "default"
    });

    // Populate cache
    let res1 = search::memory_search(&ctx, query_params.clone());
    assert!(res1.as_array().is_some());
    assert_eq!(ctx.search_cache.stats().entries, 1);

    // Verify it hits exact cache
    let res2 = search::memory_search(&ctx, query_params.clone());
    assert!(res2.as_array().is_some());
    assert_eq!(ctx.search_cache.stats().exact_hits, 1);

    // Update memory content via MCP handler
    let update_params = json!({
        "id": mem_id,
        "content": "Updated memory content with new caching semantics"
    });
    memory_crud::memory_update(&ctx, update_params);

    // Verify cache was invalidated: cache entries dropped
    assert_eq!(ctx.search_cache.stats().entries, 0);

    // Subsequent search must be a miss and repopulate cache
    let res3 = search::memory_search(&ctx, query_params);
    assert!(res3.as_array().is_some());
    assert_eq!(ctx.search_cache.stats().entries, 1);
}

#[test]
fn test_search_cache_management_mcp_tools() {
    let ctx = test_ctx();
    create_sample_memory(
        &ctx,
        "Exploring memory search and caching feedback loops",
        "search",
    );

    let query = "memory search caching feedback";
    let search_params = json!({
        "query": query,
        "workspace": "default"
    });

    // Run search to populate cache
    search::memory_search(&ctx, search_params.clone());
    search::memory_search(&ctx, search_params);

    // Check stats via search_cache_stats tool
    let stats_val = search::search_cache_stats(&ctx, json!({}));
    assert!(stats_val["hits"].as_u64().unwrap_or(0) >= 1);

    // Record negative feedback via search_cache_feedback tool (tightens threshold)
    let initial_threshold = ctx.search_cache.current_threshold();
    let feedback_res = search::search_cache_feedback(
        &ctx,
        json!({
            "query": query,
            "positive": false,
            "workspace": "default"
        }),
    );
    assert_eq!(feedback_res["recorded"].as_bool(), Some(true));
    let new_threshold = feedback_res["current_threshold"].as_f64().unwrap() as f32;
    assert!(new_threshold >= initial_threshold);

    // Clear cache via search_cache_clear tool
    let clear_res = search::search_cache_clear(&ctx, json!({}));
    assert_eq!(clear_res["cleared"].as_bool(), Some(true));

    let stats_after = search::search_cache_stats(&ctx, json!({}));
    assert_eq!(stats_after["entries"].as_u64(), Some(0));
}

// ── memory_cache_clear: one response contract for every scope ───────────────

fn admin_principal(namespace: Option<&str>) -> TransportPrincipal {
    TransportPrincipal::from_token_claims(TokenClaims {
        user_id: UserId::from_string("agent-cache"),
        key_id: "key-agent-cache".to_string(),
        permissions: PermissionSet::admin(),
        namespace: namespace.map(str::to_string),
        issued_at: Utc::now(),
        expires_at: None,
    })
    .expect("valid token claims")
}

fn put_cache_entry(ctx: &handlers::HandlerContext, query: &str, workspace: Option<&str>) {
    ctx.search_cache.put(
        query,
        None,
        CacheFilterParams {
            workspace: workspace.map(str::to_string),
            ..Default::default()
        },
        Vec::new(),
    );
}

/// Two `tenant-a` entries, one `tenant-b` entry and one workspace-less entry.
fn ctx_with_cached_entries() -> handlers::HandlerContext {
    let ctx = test_ctx();
    put_cache_entry(&ctx, "alpha one", Some("tenant-a"));
    put_cache_entry(&ctx, "alpha two", Some("tenant-a"));
    put_cache_entry(&ctx, "beta one", Some("tenant-b"));
    put_cache_entry(&ctx, "nowhere one", None);
    assert_eq!(ctx.search_cache.stats().entries, 4);
    ctx
}

fn cleared(entries: u64) -> Value {
    json!({"success": true, "entries_cleared": entries})
}

#[test]
fn memory_cache_clear_unscoped_keeps_its_wire_shape() {
    let ctx = ctx_with_cached_entries();

    let response = retrieval::memory_cache_clear(&ctx, json!({}));

    assert_eq!(response, cleared(4));
    assert_eq!(ctx.search_cache.stats().entries, 0);
}

#[test]
fn memory_cache_clear_scoped_returns_the_unscoped_shape() {
    let ctx = ctx_with_cached_entries();

    let response = retrieval::memory_cache_clear(&ctx, json!({"workspace": "tenant-a"}));

    // tenant-a's two entries plus the workspace-less one (it may hold tenant-a rows).
    assert_eq!(
        response,
        cleared(3),
        "same keys as the unscoped call: {response}"
    );
    assert_eq!(ctx.search_cache.stats().entries, 1, "tenant-b must survive");
}

#[test]
fn memory_cache_clear_scoped_dispatch_for_restricted_principal() {
    let mut ctx = ctx_with_cached_entries();
    ctx.principal = Some(admin_principal(Some("tenant-a")));

    let response = handlers::dispatch(&ctx, "memory_cache_clear", json!({"workspace": "tenant-a"}));
    assert_eq!(response, cleared(3), "restricted principal: {response}");
    assert_eq!(ctx.search_cache.stats().entries, 1, "tenant-b must survive");

    // A foreign workspace is denied and evicts nothing.
    let denied = handlers::dispatch(&ctx, "memory_cache_clear", json!({"workspace": "tenant-b"}));
    assert_eq!(denied["error"]["code"], "permission_denied", "{denied}");
    assert_eq!(ctx.search_cache.stats().entries, 1);
}

#[test]
fn memory_cache_clear_without_workspace_is_denied_for_a_restricted_principal() {
    let mut ctx = ctx_with_cached_entries();
    ctx.principal = Some(admin_principal(Some("tenant-a")));

    // Direct handler call: a restricted principal must name its workspace;
    // an unscoped clear would evict other tenants' entries.
    let response = retrieval::memory_cache_clear(&ctx, json!({}));

    assert_eq!(response["error"]["code"], "permission_denied", "{response}");
    assert_eq!(
        response["error"]["tool"], "memory_cache_clear",
        "{response}"
    );
    assert_eq!(
        ctx.search_cache.stats().entries,
        4,
        "nothing may be evicted"
    );
}

#[test]
fn memory_cache_clear_unrestricted_principal_uses_the_same_shapes() {
    let mut ctx = ctx_with_cached_entries();
    ctx.principal = Some(admin_principal(None));

    let scoped = handlers::dispatch(&ctx, "memory_cache_clear", json!({"workspace": "tenant-b"}));
    assert_eq!(
        scoped,
        cleared(2),
        "scoped, unrestricted principal: {scoped}"
    );
    assert_eq!(ctx.search_cache.stats().entries, 2);

    let all = handlers::dispatch(&ctx, "memory_cache_clear", json!({}));
    assert_eq!(all, cleared(2), "unscoped, unrestricted principal: {all}");
    assert_eq!(ctx.search_cache.stats().entries, 0);
}

#[test]
fn search_cache_clear_keeps_its_own_wire_shape() {
    let ctx = ctx_with_cached_entries();

    let scoped = search::search_cache_clear(&ctx, json!({"workspace": "tenant-a"}));
    assert_eq!(
        scoped,
        json!({"cleared": true, "scope": "workspace", "workspace": "tenant-a"})
    );
    let all = search::search_cache_clear(&ctx, json!({}));
    assert_eq!(all, json!({"cleared": true, "scope": "all"}));
}

// ── search cache isolation across principals and workspaces ─────────────────
//
// The cache key carries every option that shapes a result (workspace(s),
// global, filters, limit, offset, ...) but not the caller. That is safe only
// because authorization runs BEFORE the lookup and forces a restricted
// principal's workspace into the key. These tests pin that ordering.

fn reader(namespace: &str) -> TransportPrincipal {
    TransportPrincipal::from_token_claims(TokenClaims {
        user_id: UserId::from_string(format!("reader-{namespace}")),
        key_id: format!("key-reader-{namespace}"),
        permissions: PermissionSet::read_only(),
        namespace: Some(namespace.to_string()),
        issued_at: Utc::now(),
        expires_at: None,
    })
    .expect("valid token claims")
}

fn create_in(ctx: &handlers::HandlerContext, content: &str, workspace: &str) {
    let created =
        memory_crud::memory_create(ctx, json!({"content": content, "workspace": workspace}));
    assert!(created["id"].is_i64(), "seed failed: {created}");
}

#[test]
fn search_cache_is_not_a_side_channel_between_principals() {
    let mut ctx = test_ctx();
    create_in(&ctx, "zebracorn alpha roadmap note", "tenant-a");
    create_in(&ctx, "zebracorn beta payroll secret", "tenant-b");

    // An unrestricted caller warms entries for every scope, including the
    // two a restricted caller might collide with.
    ctx.principal = Some(admin_principal(None));
    for params in [
        json!({"query": "zebracorn"}),
        json!({"query": "zebracorn", "global": true}),
        json!({"query": "zebracorn", "workspace": "tenant-b"}),
        json!({"query": "zebracorn", "workspaces": ["tenant-b"]}),
    ] {
        let warmed = search::memory_search(&ctx, params.clone());
        assert!(warmed.is_array(), "warm-up {params} failed: {warmed}");
    }
    assert!(ctx.search_cache.stats().entries >= 3);

    // A tenant-a principal is refused every scope that has a cached entry
    // holding tenant-b rows, and its own scope never contains them.
    ctx.principal = Some(reader("tenant-a"));
    for params in [
        json!({"query": "zebracorn", "workspace": "tenant-b"}),
        json!({"query": "zebracorn", "workspaces": ["tenant-b"]}),
        json!({"query": "zebracorn", "global": true}),
        json!({"query": "zebracorn"}),
        json!({"query": "zebracorn", "workspace": "tenant-a", "filter": {"workspace": "tenant-b"}}),
    ] {
        let denied = search::memory_search(&ctx, params.clone());
        assert_eq!(
            denied["error"]["code"], "permission_denied",
            "{params} must be refused despite a warm cache: {denied}"
        );
        assert!(
            !denied.to_string().contains("payroll"),
            "{params}: {denied}"
        );
    }
    for params in [
        json!({"query": "zebracorn", "workspace": "tenant-a"}),
        json!({"query": "zebracorn", "workspaces": ["tenant-a"]}),
    ] {
        for attempt in 0..2 {
            // The second attempt is served from the cache.
            let own = search::memory_search(&ctx, params.clone());
            assert!(own.is_array(), "{params} attempt {attempt}: {own}");
            assert!(!own.to_string().contains("payroll"), "{params}: {own}");
            assert!(own.to_string().contains("roadmap"), "{params}: {own}");
        }
    }

    assert!(
        ctx.search_cache.stats().exact_hits >= 2,
        "the repeated own-scope searches must be served from the cache"
    );

    // And the other way round: tenant-b never sees tenant-a's cached rows.
    ctx.principal = Some(reader("tenant-b"));
    let denied =
        search::memory_search(&ctx, json!({"query": "zebracorn", "workspace": "tenant-a"}));
    assert_eq!(denied["error"]["code"], "permission_denied", "{denied}");
    let own = search::memory_search(&ctx, json!({"query": "zebracorn", "workspace": "tenant-b"}));
    assert!(!own.to_string().contains("roadmap"), "{own}");
}

fn hit_ids(response: &Value) -> Vec<i64> {
    response
        .as_array()
        .unwrap_or_else(|| panic!("results array expected: {response}"))
        .iter()
        .map(|hit| hit["memory"]["id"].as_i64().expect("memory id"))
        .collect()
}

#[test]
fn a_write_also_evicts_the_listing_adopted_from_a_similar_query() {
    let mut ctx = test_ctx();
    ctx.embedder = Arc::new(CountingEmbedder {
        dimensions: ctx.embedder.dimensions(),
        calls: 0.into(),
    });
    let created: Vec<i64> = (0..6)
        .map(|i| create_sample_memory(&ctx, &format!("adopted listing entry {i}"), "adopted"))
        .collect();
    let search = |query: &str, offset: i64| {
        let params = json!({
            "query": query, "strategy": "hybrid", "workspace": "default",
            "limit": 2, "offset": offset,
        });
        search::memory_search(&ctx, params)
    };

    let first = search("adopted listing", 0);
    let semantic_hits = ctx.search_cache.stats().semantic_hits;
    assert_eq!(search("entry listing", 0), first, "adopted page");
    assert_eq!(ctx.search_cache.stats().semantic_hits, semantic_hits + 1);
    assert_eq!(ctx.search_cache.stats().entries, 2);

    // Each cached listing holds the whole window, so the write is noticed even
    // when the changed memory was not on the page that was served.
    let shown = hit_ids(&first);
    let hidden = created.iter().find(|id| !shown.contains(id)).unwrap();
    let updated = memory_crud::memory_update(
        &ctx,
        json!({"id": hidden, "content": "rewritten without those words"}),
    );
    assert_eq!(updated["id"], *hidden, "{updated}");
    assert_eq!(ctx.search_cache.stats().entries, 0);
}

#[test]
fn cached_listings_stay_within_the_byte_budget() {
    const CONTENT_BYTES: usize = 4096;
    let mut ctx = test_ctx();
    for i in 0..12 {
        let filler = "x".repeat(CONTENT_BYTES);
        create_sample_memory(&ctx, &format!("budget listing {i} {filler}"), "budget");
    }
    // Each `limit` has its own cache key, so every search caches a listing.
    let search = |ctx: &handlers::HandlerContext, limit: usize| {
        let params = json!({
            "query": "budget listing", "strategy": "hybrid", "workspace": "default",
            "limit": limit,
        });
        let found = search::memory_search(ctx, params);
        assert_eq!(hit_ids(&found).len(), limit, "{found}");
    };

    search(&ctx, 1);
    let one = ctx.search_cache.stats().bytes_used;
    assert!(
        one > 6 * CONTENT_BYTES,
        "the whole window counts, not just the page: {one}"
    );

    let max_bytes = 2 * one + one / 2;
    ctx.search_cache = Arc::new(SearchResultCache::new(AdaptiveCacheConfig {
        max_bytes,
        ..Default::default()
    }));
    for limit in 1..=8 {
        search(&ctx, limit);
        assert!(ctx.search_cache.stats().bytes_used <= max_bytes, "{limit}");
    }

    let stats = search::search_cache_stats(&ctx, json!({}));
    assert_eq!(stats["entries"], 2, "{stats}");
    assert_eq!(stats["evictions"], 6, "{stats}");
    assert_eq!(stats["max_bytes"], max_bytes, "{stats}");
}

#[test]
fn an_adopted_listing_expires_together_with_its_source() {
    use std::time::Duration;

    let mut ctx = test_ctx();
    ctx.embedder = Arc::new(CountingEmbedder {
        dimensions: ctx.embedder.dimensions(),
        calls: 0.into(),
    });
    ctx.search_cache = Arc::new(SearchResultCache::new(AdaptiveCacheConfig {
        ttl_seconds: 2,
        ..Default::default()
    }));
    create_sample_memory(&ctx, "short lived listing", "ttl");
    let search = |query: &str| {
        let params = json!({"query": query, "strategy": "hybrid", "workspace": "default"});
        let found = search::memory_search(&ctx, params);
        assert_eq!(hit_ids(&found).len(), 1, "{query}: {found}");
    };

    search("source listing");
    std::thread::sleep(Duration::from_millis(1000));
    search("adopting listing");
    let adopted = ctx.search_cache.stats();
    assert_eq!(adopted.semantic_hits, 1);

    // Past the source's TTL, but well within one counted from the adoption.
    std::thread::sleep(Duration::from_millis(1100));
    search("adopting listing");
    assert_eq!(ctx.search_cache.stats().hits, adopted.hits, "recomputed");
}

/// Cosine similarity between a text starting with "near" and any other one:
/// above the initial 0.90 threshold of `test_ctx`, below the 0.91 that one
/// negative feedback leads to.
const NEAR_SIMILARITY: f32 = 0.905;

struct NearEmbedder {
    dimensions: usize,
}

impl Embedder for NearEmbedder {
    fn embed(&self, text: &str) -> engram::error::Result<Vec<f32>> {
        let mut vector = vec![0.0; self.dimensions];
        if text.starts_with("near") {
            vector[0] = NEAR_SIMILARITY;
            vector[1] = (1.0 - NEAR_SIMILARITY * NEAR_SIMILARITY).sqrt();
        } else {
            vector[0] = 1.0;
        }
        Ok(vector)
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn model_name(&self) -> &str {
        "near-similarity-test"
    }
}

#[test]
fn negative_feedback_blocks_adoptions_across_rejected_filters_in_the_workspace() {
    let mut ctx = test_ctx();
    ctx.embedder = Arc::new(NearEmbedder {
        dimensions: ctx.embedder.dimensions(),
    });
    for i in 0..3 {
        create_sample_memory(&ctx, &format!("feedback listing {i}"), "tagged");
    }
    let search = |query: &str, tags: Value| {
        let params = json!({
            "query": query, "strategy": "hybrid", "workspace": "default",
            "limit": 2, "tags": tags,
        });
        let found = search::memory_search(&ctx, params);
        assert_eq!(hit_ids(&found).len(), 2, "{query}: {found}");
    };
    let hits = || {
        let stats = ctx.search_cache.stats();
        (stats.exact_hits, stats.semantic_hits)
    };

    for tags in [json!(null), json!(["tagged"])] {
        search("feedback listing", tags.clone());
        search("near feedback listing", tags);
    }
    assert_eq!(hits(), (0, 2), "both filter sets adopted");
    search("near feedback listing", json!(null));
    assert_eq!(hits(), (1, 2), "the adopted listing answers repeats");

    let feedback = search::search_cache_feedback(
        &ctx,
        json!({"query": "near feedback listing", "positive": false, "workspace": "default"}),
    );
    assert_eq!(feedback["recorded"], true, "{feedback}");
    assert_eq!(ctx.search_cache.stats().entries, 2);

    search("near feedback listing", json!(null));
    assert_eq!(hits(), (1, 2), "the rejected listing must be recomputed");
    search("near feedback listing", json!(["tagged"]));
    assert_eq!(hits(), (1, 2), "the tagged listing must also be recomputed");
}

const SOURCE_QUERY: &str = "rejected listing alpha";
const REJECTING_QUERY: &str = "rejected listing beta";

/// Gives `REJECTING_QUERY` the cosine `similarity` to every other text.
struct RejectingEmbedder {
    dimensions: usize,
    similarity: f32,
}

impl Embedder for RejectingEmbedder {
    fn embed(&self, text: &str) -> engram::error::Result<Vec<f32>> {
        let similarity = if text == REJECTING_QUERY {
            self.similarity
        } else {
            1.0
        };
        let mut vector = vec![0.0; self.dimensions];
        vector[0] = similarity;
        vector[1] = (1.0 - similarity * similarity).sqrt();
        Ok(vector)
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn model_name(&self) -> &str {
        "rejected-listing-test"
    }
}

/// Each query matches only its own three memories by keyword, so the two
/// listings of a workspace start differently.
fn rejection_ctx(similarity: f32) -> handlers::HandlerContext {
    let mut ctx = test_ctx();
    ctx.embedder = Arc::new(RejectingEmbedder {
        dimensions: ctx.embedder.dimensions(),
        similarity,
    });
    for workspace in ["default", "other"] {
        for i in 0..3 {
            create_in(&ctx, &format!("{SOURCE_QUERY} {i}"), workspace);
            create_in(&ctx, &format!("{REJECTING_QUERY} {i}"), workspace);
        }
    }
    ctx
}

fn rejection_search(ctx: &handlers::HandlerContext, query: &str, workspace: &str) -> Vec<i64> {
    let params = json!({
        "query": query, "strategy": "hybrid", "rerank": false,
        "workspace": workspace, "limit": 2,
    });
    let ids = hit_ids(&search::memory_search(ctx, params));
    assert_eq!(ids.len(), 2, "{query} in {workspace}");
    ids
}

/// Exact and semantic hits so far.
fn cache_hits(ctx: &handlers::HandlerContext) -> (u64, u64) {
    let stats = ctx.search_cache.stats();
    (stats.exact_hits, stats.semantic_hits)
}

fn reject_in_default(ctx: &handlers::HandlerContext, similarity: f32) {
    let feedback = search::search_cache_feedback(
        ctx,
        json!({"query": REJECTING_QUERY, "positive": false, "workspace": "default"}),
    );
    assert_eq!(feedback["recorded"], true, "{feedback}");
    let threshold = ctx.search_cache.current_threshold();
    assert!(similarity > threshold, "the source is still similar enough");
}

fn adopt_in_both_workspaces(ctx: &handlers::HandlerContext) {
    for workspace in ["default", "other"] {
        let source = rejection_search(ctx, SOURCE_QUERY, workspace);
        let adopted = rejection_search(ctx, REJECTING_QUERY, workspace);
        assert_eq!(adopted, source, "adopted in {workspace}");
    }
    assert_eq!(cache_hits(ctx), (0, 2), "one adoption per workspace");
    assert_eq!(ctx.search_cache.stats().entries, 4);
}

/// Call after `adopt_in_both_workspaces`, a rejection in `default` and the
/// eviction of every entry. Stores both sources again: `other` rejected nothing
/// and must adopt its source, so only the rejection can stop `default`.
fn assert_only_default_refuses_the_new_source(ctx: &handlers::HandlerContext, similarity: f32) {
    assert_eq!(ctx.search_cache.stats().entries, 0, "no copy is left");
    let source = rejection_search(ctx, SOURCE_QUERY, "default");
    let other_source = rejection_search(ctx, SOURCE_QUERY, "other");
    assert_eq!(cache_hits(ctx), (0, 2), "{similarity}: searched again");
    assert_eq!(ctx.search_cache.stats().entries, 2, "stored again");

    let adopted = rejection_search(ctx, REJECTING_QUERY, "other");
    assert_eq!(adopted, other_source, "{similarity}: control");
    assert_eq!(cache_hits(ctx), (0, 3), "{similarity}: control");

    let fresh = rejection_search(ctx, REJECTING_QUERY, "default");
    assert_eq!(cache_hits(ctx), (0, 3), "{similarity}: adopted again");
    assert_ne!(fresh, source, "{similarity}");

    // The new source was there to adopt all along.
    assert_eq!(rejection_search(ctx, SOURCE_QUERY, "default"), source);
    assert_eq!(cache_hits(ctx), (1, 3), "{similarity}");
}

#[test]
fn feedback_after_a_write_evicted_the_adopted_listing_still_rejects_it() {
    for similarity in [0.97, 1.0] {
        let ctx = rejection_ctx(similarity);
        adopt_in_both_workspaces(&ctx);

        for workspace in ["default", "other"] {
            create_in(&ctx, "unrelated write", workspace);
        }
        assert_eq!(ctx.search_cache.stats().entries, 0, "evicted by the writes");
        reject_in_default(&ctx, similarity);

        assert_only_default_refuses_the_new_source(&ctx, similarity);
    }
}

#[test]
fn a_rejection_survives_the_cleanup_of_an_expired_memory_elsewhere() {
    for similarity in [0.97, 1.0] {
        let ctx = rejection_ctx(similarity);
        create_in(&ctx, "expired note", "expired");
        // `memory_set_expiration` refuses a TTL that is already over.
        let expired = ctx.storage.with_transaction(|conn| {
            Ok(conn.execute(
                "UPDATE memories SET expires_at = '2000-01-01T00:00:00Z'
                 WHERE workspace = 'expired'",
                [],
            )?)
        });
        assert_eq!(expired.expect("expire the note"), 1);
        adopt_in_both_workspaces(&ctx);

        reject_in_default(&ctx, similarity);
        assert_eq!(ctx.search_cache.stats().entries, 3, "one copy rejected");
        let cleanup = handlers::dispatch(&ctx, "memory_cleanup_expired", json!({}));
        assert_eq!(cleanup["deleted"], 1, "{cleanup}");

        assert_only_default_refuses_the_new_source(&ctx, similarity);
    }
}

#[test]
fn a_rejection_survives_embedding_publication_for_a_deleted_memory() {
    for similarity in [0.97, 1.0] {
        let ctx = rejection_ctx(similarity);
        adopt_in_both_workspaces(&ctx);
        reject_in_default(&ctx, similarity);

        // The job finished after its memory disappeared. There is no workspace to read.
        engram::search::hnsw_sync::publish_drained_embedding(
            &ctx.storage,
            None,
            &ctx.search_cache,
            ctx.embedder.model_name(),
            i64::MAX,
        );
        assert_only_default_refuses_the_new_source(&ctx, similarity);
    }
}

#[test]
fn a_rejected_listing_does_not_return_on_the_next_search_however_similar() {
    for similarity in [0.97, 1.0] {
        let ctx = rejection_ctx(similarity);
        let search = |query: &str, workspace: &str| rejection_search(&ctx, query, workspace);
        let hits = || cache_hits(&ctx);

        let source = search(SOURCE_QUERY, "default");
        assert_eq!(search(REJECTING_QUERY, "default"), source, "adopted");
        let other_source = search(SOURCE_QUERY, "other");
        assert_eq!(search(REJECTING_QUERY, "other"), other_source, "adopted");
        assert_eq!(hits(), (0, 2), "{similarity}");

        reject_in_default(&ctx, similarity);

        let fresh = search(REJECTING_QUERY, "default");
        assert_eq!(hits(), (0, 2), "{similarity}: searched again");
        assert_ne!(fresh, source, "{similarity}");

        // The new listing is cached. Everything else is served as before.
        assert_eq!(search(REJECTING_QUERY, "default"), fresh);
        assert_eq!(hits(), (1, 2), "{similarity}");
        assert_eq!(search(SOURCE_QUERY, "default"), source);
        assert_eq!(search(REJECTING_QUERY, "other"), other_source);
        assert_eq!(hits(), (3, 2), "{similarity}");
    }
}

#[test]
fn shallow_pages_without_rerank_match_the_full_window_and_keep_the_project_boost() {
    let ctx = test_ctx();
    for i in 0..30 {
        create_sample_memory(&ctx, &format!("boostprobe {i}"), "plain");
    }
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    // The longest content has the lowest BM25 rank: only the boost lifts it.
    let boosted = memory_crud::memory_create(
        &ctx,
        json!({
            "content": format!("boostprobe{}", " filler".repeat(60)),
            "tags": ["project-context"],
            "metadata": {"project_path": cwd.to_string_lossy()},
            "workspace": "default",
        }),
    );
    let page = |strategy: &str, limit: usize, offset: usize| {
        // HNSW is off here, so uncached semantic pages use the exact scan.
        // TF-IDF similarity can be negative: keep every memory eligible.
        let params = json!({
            "query": "boostprobe", "strategy": strategy, "rerank": false,
            "workspace": "default", "min_score": -1.0, "skip_cache": true,
            "limit": limit, "offset": offset,
        });
        hit_ids(&search::memory_search(&ctx, params))
    };

    let boosted_id = boosted["id"].as_i64().expect("boosted id");
    assert_eq!(page("keyword", 1, 0), [boosted_id]);
    for strategy in ["keyword", "semantic"] {
        let whole = page(strategy, 200, 0);
        assert_eq!(whole.len(), 31, "{strategy}");
        for offset in 0..whole.len() {
            assert_eq!(
                page(strategy, 1, offset),
                whole[offset..=offset],
                "{strategy}: offset {offset}"
            );
        }
    }
}

struct CountingEmbedder {
    dimensions: usize,
    calls: std::sync::atomic::AtomicUsize,
}

impl CountingEmbedder {
    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Embedder for CountingEmbedder {
    fn embed(&self, _text: &str) -> engram::error::Result<Vec<f32>> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Both distinct test queries must match semantically without relying on
        // the tokenization or similarity behavior of any real provider.
        Ok(vec![1.0; self.dimensions])
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn model_name(&self) -> &str {
        "cache-compatibility-test"
    }
}

#[test]
fn search_cache_hit_wire_compatibility() {
    let mut ctx = test_ctx();
    for (workspace, tag, content) in [
        ("tenant-a", "roadmap", "cachecompat notes"),
        ("tenant-a", "roadmap", "cachecompat release milestones"),
        (
            "tenant-a",
            "roadmap",
            "cachecompat quarterly planning meeting",
        ),
        (
            "tenant-b",
            "roadmap",
            "cachecompat schedule across both teams",
        ),
        (
            "tenant-a",
            "private",
            "cachecompat personal notes for tomorrow",
        ),
    ] {
        let created = memory_crud::memory_create(
            &ctx,
            json!({"content": content, "workspace": workspace, "tags": [tag]}),
        );
        assert!(created["id"].is_i64(), "seed failed: {created}");
    }

    let embedder = Arc::new(CountingEmbedder {
        dimensions: ctx.embedder.dimensions(),
        calls: 0.into(),
    });
    ctx.embedder = embedder.clone();

    // Cover both response shapes and both fresh-search formatting branches.
    for global in [false, true] {
        ctx.principal = (!global).then(|| reader("tenant-a"));
        // Hybrid, because keyword searches never embed the query and so have no
        // semantic cache tier.
        let mut params = json!({
            "query": "cachecompat", "global": global, "strategy": "hybrid",
            "rerank": global, "policy_rerank": true, "tags": ["roadmap"], "offset": 0, "limit": 2,
        });
        if !global {
            params["workspace"] = json!("tenant-a");
        }

        let before = ctx.search_cache.stats();
        let calls = embedder.calls();
        let fresh = search::memory_search(&ctx, params.clone());
        let rows = fresh.as_array().expect("fresh results array");
        assert_eq!(rows.len(), 2, "{params}: {fresh}");
        for row in rows {
            assert_eq!(
                row.as_object().expect("result object").len(),
                if global { 4 } else { 3 }
            );
            assert!(row["memory"]["id"].is_i64() && row["score"].is_number());
            assert_eq!(row["match_info"]["strategy"], "hybrid");
            assert_eq!(row["memory"]["tags"], json!(["roadmap"]));
            if global {
                assert_eq!(row["workspace"], row["memory"]["workspace"]);
            } else {
                assert_eq!(row["memory"]["workspace"], "tenant-a");
                assert!(row.get("workspace").is_none());
            }
        }
        assert_eq!(embedder.calls(), calls + 1);

        let mut exact = params.clone();
        exact["query"] = json!(" CACHECOMPAT ");
        assert_eq!(search::memory_search(&ctx, exact), fresh, "exact page");
        assert_eq!(embedder.calls(), calls + 1);

        let mut semantic = params.clone();
        semantic["query"] = json!("cachecompat roadmap");
        assert_eq!(
            search::memory_search(&ctx, semantic),
            fresh,
            "semantic page"
        );
        assert_eq!(embedder.calls(), calls + 2);
        let hits = ctx.search_cache.stats();
        assert_eq!(hits.exact_hits, before.exact_hits + 1);
        assert_eq!(hits.semantic_hits, before.semantic_hits + 1);
        assert_eq!(hits.entries, before.entries + 2);

        let mut bypass = params.clone();
        bypass["skip_cache"] = json!(true);
        assert_eq!(search::memory_search(&ctx, bypass), fresh, "uncached page");

        let mut explain = params.clone();
        explain["explain"] = json!(true);
        let explanation = search::memory_search(&ctx, explain);
        assert_eq!(explanation["reranked"], global);
        assert_eq!(
            explanation["results"]
                .as_array()
                .expect("explained page")
                .len(),
            2
        );

        let mut policy_explain = params.clone();
        policy_explain["policy_explain"] = json!(true);
        let policy = search::memory_search(&ctx, policy_explain);
        assert!(policy[0]["policy"].is_object(), "{policy}");

        let mut past_end = params.clone();
        past_end["offset"] = json!(10);
        assert_eq!(search::memory_search(&ctx, past_end), json!([]));

        let mut other_tag = params;
        other_tag["tags"] = json!(["private"]);
        let private = search::memory_search(&ctx, other_tag);
        assert_eq!(private.as_array().unwrap().len(), 1);
        assert_eq!(private[0]["memory"]["tags"], json!(["private"]));
        assert_eq!(
            private[0]["memory"]["content"],
            "cachecompat personal notes for tomorrow"
        );
        assert_eq!(embedder.calls(), calls + 6);
        assert_eq!(ctx.search_cache.stats().hits, hits.hits + 1);
    }
}
