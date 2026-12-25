//! `memory_search` through `tools/call`: page stability over a reranked window,
//! and behavior while the query-embedding provider is failing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use engram::embedding::Embedder;
use engram::error::{EngramError, Result};
use serde_json::{json, Value};

use super::{call_tool_json, TestHandler};

const WORKSPACE: &str = "search-pages";
const ELIGIBLE: usize = 130;
const PAGE: usize = 20;

/// Search `WORKSPACE` with `extra` arguments merged over the defaults.
fn search(handler: &TestHandler, extra: &[&Value]) -> Value {
    let mut arguments = json!({
        "query": "pagewindow shared entry",
        "workspace": WORKSPACE,
        "min_score": 0.0,
    });
    for overrides in extra {
        for (key, value) in overrides.as_object().expect("argument object") {
            arguments[key] = value.clone();
        }
    }
    call_tool_json(handler, 2, "memory_search", arguments)
}

fn ids(response: &Value) -> Vec<i64> {
    response
        .as_array()
        .unwrap_or_else(|| panic!("memory_search must return an array: {response}"))
        .iter()
        .map(|hit| hit["memory"]["id"].as_i64().expect("memory id"))
        .collect()
}

/// `ELIGIBLE` memories that all match the query. Length and importance are
/// uncorrelated with creation order, so reranking really moves items.
fn seeded_handler() -> (TestHandler, Vec<i64>) {
    let handler = TestHandler::new();
    let created = (0..ELIGIBLE)
        .map(|index| {
            let memory = call_tool_json(
                &handler,
                1,
                "memory_create",
                json!({
                    "content": format!(
                        "pagewindow shared entry {index}{}",
                        " filler".repeat(index % 7)
                    ),
                    "workspace": WORKSPACE,
                    "importance": ((index * 37) % ELIGIBLE) as f64 / ELIGIBLE as f64,
                }),
            );
            memory["id"].as_i64().expect("created id")
        })
        .collect();
    (handler, created)
}

fn sorted(mut ids: Vec<i64>) -> Vec<i64> {
    ids.sort_unstable();
    ids
}

#[test]
fn memory_search_pages_are_slices_of_the_single_query() {
    let (handler, created) = seeded_handler();
    let modes = [
        json!({"rerank_strategy": "heuristic"}),
        json!({"rerank_strategy": "multi_signal"}),
        json!({"rerank_strategy": "none"}),
        json!({"rerank": false}),
        json!({"policy_rerank": true}),
        json!({"rerank": false, "policy_rerank": true}),
    ];

    for strategy in ["keyword", "hybrid"] {
        let strategy = json!({"strategy": strategy});
        for mode in &modes {
            let context = format!("{strategy} {mode}");
            let whole = ids(&search(
                &handler,
                &[&strategy, mode, &json!({"limit": ELIGIBLE})],
            ));
            // Sorted equality without dedup also proves there are no repeats.
            assert_eq!(sorted(whole.clone()), created, "{context}: coverage");

            let mut paged = Vec::new();
            for offset in (0..ELIGIBLE).step_by(PAGE) {
                let page = ids(&search(
                    &handler,
                    &[&strategy, mode, &json!({"limit": PAGE, "offset": offset})],
                ));
                assert_eq!(
                    page.len(),
                    PAGE.min(ELIGIBLE - offset),
                    "{context}: page at offset {offset}"
                );
                paged.extend(page);
            }
            assert_eq!(paged, whole, "{context}: pages must match one query");

            let past_end = search(
                &handler,
                &[&strategy, mode, &json!({"limit": PAGE, "offset": ELIGIBLE})],
            );
            assert_eq!(past_end, json!([]), "{context}: page past the end");
        }
    }
}

#[test]
fn memory_search_reaches_past_the_reranker_candidate_cap() {
    let (handler, created) = seeded_handler();

    let whole = ids(&search(&handler, &[&json!({"limit": 150})]));
    assert_eq!(sorted(whole.clone()), created, "limit above 100");

    let deep = ids(&search(&handler, &[&json!({"limit": PAGE, "offset": 100})]));
    assert_eq!(deep, whole[100..100 + PAGE], "offset at the reranker cap");

    // Past the retrieval window the depth follows the request: still complete.
    let wide = ids(&search(&handler, &[&json!({"limit": 250})]));
    assert_eq!(sorted(wide), created);
}

#[test]
fn memory_search_survives_extreme_limits_and_offsets() {
    let (handler, created) = seeded_handler();

    for strategy in ["keyword", "semantic", "hybrid"] {
        let strategy_arg = json!({"strategy": strategy});
        let all = ids(&search(
            &handler,
            &[&strategy_arg, &json!({"limit": i64::MAX})],
        ));
        if strategy != "semantic" {
            assert_eq!(sorted(all), created, "{strategy}: limit i64::MAX");
        }
        for args in [
            json!({"offset": i64::MAX}),
            json!({"limit": i64::MAX, "offset": i64::MAX}),
            json!({"limit": 0}),
            json!({"limit": 0, "offset": 5}),
        ] {
            assert_eq!(
                search(&handler, &[&strategy_arg, &args]),
                json!([]),
                "{strategy}: {args}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Query-embedding provider failures.
// ---------------------------------------------------------------------------

const DIMS: usize = 8;

/// Counts calls and fails the next `failures` of them. Every text gets the same
/// vector, so a semantic match never depends on shared words.
struct FlakyEmbedder {
    calls: AtomicUsize,
    failures: AtomicUsize,
}

impl FlakyEmbedder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            failures: AtomicUsize::new(0),
        })
    }

    fn fail_next(&self, count: usize) {
        self.failures.store(count, Ordering::SeqCst);
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Embedder for FlakyEmbedder {
    fn embed(&self, _text: &str) -> Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let failed = self
            .failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if failed {
            return Err(EngramError::Embedding("provider outage".to_string()));
        }
        Ok(vec![0.5; DIMS])
    }

    fn dimensions(&self) -> usize {
        DIMS
    }

    fn model_name(&self) -> &str {
        "flaky-search-test"
    }
}

fn flaky_handler() -> (TestHandler, Arc<FlakyEmbedder>, i64) {
    let embedder = FlakyEmbedder::new();
    let handler = TestHandler::with_embedder(embedder.clone());
    let memory = call_tool_json(
        &handler,
        1,
        "memory_create",
        json!({"content": "quarterly budget review", "workspace": WORKSPACE}),
    );
    let id = memory["id"].as_i64().expect("created id");
    (handler, embedder, id)
}

#[test]
fn degraded_search_is_not_cached_and_the_next_call_recovers() {
    for (strategy, recovered_strategy) in [("auto", "hybrid"), ("semantic", "semantic_only")] {
        for rerank in [true, false] {
            let context = format!("strategy={strategy} rerank={rerank}");
            let (handler, embedder, id) = flaky_handler();
            // Shares no word with the memory: only the vector can match it.
            let args = json!({
                "query": "unrelated words about something else",
                "strategy": strategy,
                "rerank": rerank,
            });
            let calls = embedder.calls();
            embedder.fail_next(1);

            assert_eq!(search(&handler, &[&args]), json!([]), "{context}: outage");
            assert_eq!(
                handler.ctx.search_cache.stats().entries,
                0,
                "{context}: a degraded result must not be cached"
            );

            let recovered = search(&handler, &[&args]);
            assert_eq!(ids(&recovered), [id], "{context}: {recovered}");
            assert_eq!(
                recovered[0]["match_info"]["strategy"], recovered_strategy,
                "{context}"
            );
            assert_eq!(embedder.calls(), calls + 2, "{context}");

            // The healthy result is cached as before.
            assert_eq!(search(&handler, &[&args]), recovered, "{context}");
            assert_eq!(embedder.calls(), calls + 2, "{context}: exact cache hit");
        }
    }
}

#[test]
fn explain_reports_degradation_only_while_the_provider_fails() {
    for rerank in [true, false] {
        let (handler, embedder, id) = flaky_handler();
        let args = json!({
            "query": "quarterly budget review",
            "rerank": rerank,
            "explain": true,
        });
        embedder.fail_next(1);

        let degraded = search(&handler, &[&args]);
        assert_eq!(
            degraded["degraded"],
            json!({
                "reason": "query_embedding_failed",
                "fallback_strategy": "keyword_only",
            }),
            "{degraded}"
        );
        assert_eq!(degraded["reranked"], rerank);
        assert_eq!(ids(&degraded["results"]), [id]);
        assert_eq!(
            degraded["results"][0]["match_info"]["strategy"],
            "keyword_only"
        );

        let healthy = search(&handler, &[&args]);
        assert!(healthy.get("degraded").is_none(), "{healthy}");
        assert_eq!(ids(&healthy["results"]), [id]);
    }
}

#[test]
fn keyword_search_never_calls_the_provider_and_stays_cacheable() {
    let (handler, embedder, id) = flaky_handler();
    let calls = embedder.calls();
    embedder.fail_next(usize::MAX);

    for args in [
        json!({"query": "quarterly budget review", "strategy": "keyword"}),
        json!({"query": "budget"}),
        json!({"query": "\"quarterly budget\""}),
    ] {
        let before = handler.ctx.search_cache.stats();
        let first = search(&handler, &[&args]);
        assert_eq!(ids(&first), [id], "{args}: {first}");
        assert_eq!(search(&handler, &[&args]), first, "{args}");
        let after = handler.ctx.search_cache.stats();
        assert_eq!(after.entries, before.entries + 1, "{args}: cached");
        assert_eq!(after.exact_hits, before.exact_hits + 1, "{args}: reused");

        let explained = search(&handler, &[&args, &json!({"explain": true})]);
        assert!(explained.get("degraded").is_none(), "{args}: {explained}");
    }
    assert_eq!(embedder.calls(), calls, "keyword search needs no embedding");
}

// ---------------------------------------------------------------------------
// Pagination across similar queries that share the semantic cache.
// ---------------------------------------------------------------------------

const QUERY_A: &str = "pagination corpus alpha";
const QUERY_B: &str = "pagination corpus beta";
const SHARED_CORPUS: usize = 3 * PAGE;

/// Every text has the same vector, so all queries are semantic neighbors, but
/// only even memories match `QUERY_A` by keyword and only odd ones `QUERY_B`.
fn similar_queries_handler() -> (TestHandler, Arc<FlakyEmbedder>) {
    let embedder = FlakyEmbedder::new();
    let handler = TestHandler::with_embedder(embedder.clone());
    for index in 0..SHARED_CORPUS {
        let word = if index % 2 == 0 { "alpha" } else { "beta" };
        let filler = " filler".repeat(index % 5);
        call_tool_json(
            &handler,
            1,
            "memory_create",
            json!({
                "content": format!("pagination corpus {word} entry {index}{filler}"),
                "workspace": WORKSPACE,
            }),
        );
    }
    (handler, embedder)
}

fn sharing_modes() -> [Value; 4] {
    [
        json!({"strategy": "hybrid"}),
        json!({"strategy": "hybrid", "rerank_strategy": "multi_signal"}),
        json!({"strategy": "hybrid", "rerank": false}),
        json!({"strategy": "hybrid", "rerank": false, "policy_rerank": true}),
    ]
}

/// Page `number` (from 0) of `query`. The first one relies on the defaults, as
/// clients do, and must still belong with the explicit pages after it.
fn numbered_page(handler: &TestHandler, mode: &Value, query: &str, number: usize) -> Vec<i64> {
    let position = if number == 0 {
        json!({})
    } else {
        json!({"limit": PAGE, "offset": number * PAGE})
    };
    ids(&search(
        handler,
        &[mode, &json!({"query": query}), &position],
    ))
}

/// The whole ordering of `query`, computed without the cache.
fn uncached_order(handler: &TestHandler, mode: &Value, query: &str) -> Vec<i64> {
    let args = json!({"query": query, "limit": SHARED_CORPUS, "skip_cache": true});
    let order = ids(&search(handler, &[mode, &args]));
    assert_eq!(order.len(), SHARED_CORPUS, "{mode} {query}: coverage");
    order
}

fn nth_page(order: &[i64], number: usize) -> &[i64] {
    &order[number * PAGE..(number + 1) * PAGE]
}

#[test]
fn a_query_that_started_its_own_listing_never_continues_with_another() {
    let (handler, _) = similar_queries_handler();
    for mode in sharing_modes() {
        let order_a = uncached_order(&handler, &mode, QUERY_A);
        let order_b = uncached_order(&handler, &mode, QUERY_B);
        let page = |query, number| numbered_page(&handler, &mode, query, number);
        // Otherwise mixing the listings would go unnoticed.
        assert_ne!(nth_page(&order_a, 1), nth_page(&order_b, 1), "{mode}");

        // Starting B at a partial offset cannot adopt A's ranking either.
        let partial = json!({"query":QUERY_B,"limit":PAGE,"offset":1});
        assert_eq!(page(QUERY_A, 0), nth_page(&order_a, 0));
        assert_eq!(
            ids(&search(&handler, &[&mode, &partial])),
            order_b[1..1 + PAGE]
        );
        handler.ctx.search_cache.clear();

        // A1, B2, A2.
        assert_eq!(page(QUERY_A, 0), nth_page(&order_a, 0), "{mode}: A1");
        assert_eq!(page(QUERY_B, 1), nth_page(&order_b, 1), "{mode}: B2");
        assert_eq!(page(QUERY_A, 1), nth_page(&order_a, 1), "{mode}: A2");
        // B started at page 2 with its own ordering, so page 1 matches it.
        assert_eq!(page(QUERY_B, 0), nth_page(&order_b, 0), "{mode}: B1");
        for number in 0..3 {
            assert_eq!(page(QUERY_A, number), nth_page(&order_a, number), "{mode}");
            assert_eq!(page(QUERY_B, number), nth_page(&order_b, number), "{mode}");
        }
    }
}

#[test]
fn a_query_served_by_a_similar_one_keeps_following_its_listing() {
    let (handler, embedder) = similar_queries_handler();
    for mode in sharing_modes() {
        let order_a = uncached_order(&handler, &mode, QUERY_A);
        let order_b = uncached_order(&handler, &mode, QUERY_B);
        let page = |query, number| numbered_page(&handler, &mode, query, number);
        assert_ne!(nth_page(&order_a, 1), nth_page(&order_b, 1), "{mode}");

        // A1, B1, B2: the semantic tier still answers B1, with A's ordering.
        assert_eq!(page(QUERY_A, 0), nth_page(&order_a, 0), "{mode}: A1");
        let before = handler.ctx.search_cache.stats();
        assert_eq!(page(QUERY_B, 0), nth_page(&order_a, 0), "{mode}: B1");
        let adopted = handler.ctx.search_cache.stats();
        assert_eq!(adopted.semantic_hits, before.semantic_hits + 1, "{mode}");

        // Another neighbor fills the cache with its own ordering in between.
        page("pagination corpus entry", 1);

        // B's pages together are one uncached ordering: no repeats, no gaps.
        let calls = embedder.calls();
        for number in 1..3 {
            let expected = nth_page(&order_a, number);
            assert_eq!(page(QUERY_B, number), expected, "{mode}: B{}", number + 1);
        }
        assert_eq!(page(QUERY_B, 0), nth_page(&order_a, 0), "{mode}: B1 again");
        assert_eq!(embedder.calls(), calls, "{mode}: exact hits need no vector");

        // `skip_cache` always gives B its own ordering.
        assert_eq!(uncached_order(&handler, &mode, QUERY_B), order_b, "{mode}");
    }
}

#[test]
fn uncached_pages_without_rerank_match_the_equivalent_large_page() {
    let (handler, created) = seeded_handler();
    for strategy in ["keyword", "semantic", "hybrid"] {
        // TF-IDF similarity can be negative: keep every memory eligible.
        let args = json!({
            "strategy": strategy, "rerank": false, "skip_cache": true, "min_score": -1.0,
        });
        // The largest page inside the window: always the full depth.
        let whole = ids(&search(&handler, &[&args, &json!({"limit": 200})]));
        assert_eq!(sorted(whole.clone()), created, "{strategy}: coverage");
        for limit in [1, 7, PAGE] {
            for offset in [0, limit, 5 * limit, ELIGIBLE - 1] {
                let position = json!({"limit": limit, "offset": offset});
                let page = ids(&search(&handler, &[&args, &position]));
                let end = (offset + limit).min(ELIGIBLE);
                assert_eq!(page, whole[offset..end], "{strategy}: {position}");
            }
        }
    }
}

#[test]
fn scope_search_limits_matching_ids_and_count() {
    let handler = TestHandler::new();
    let mut ids = Vec::new();
    for content in ["scopelimit alpha", "scopelimit beta"] {
        let memory = call_tool_json(&handler, 1, "memory_create", json!({"content":content}));
        ids.push(memory["id"].as_i64().unwrap());
    }
    ids.reverse();
    let null_limit = call_tool_json(
        &handler,
        2,
        "scope_search",
        json!({"query":"scopelimit","scope_path":"global","limit":null}),
    );
    assert_eq!(null_limit["memory_ids"], json!(ids));
    for limit in [None, Some(1), Some(0)] {
        let mut args = json!({"query":"scopelimit","scope_path":"global"});
        if let Some(n) = limit {
            args["limit"] = json!(n);
        }
        let result = call_tool_json(&handler, 2, "scope_search", args);
        let expected = &ids[..limit.unwrap_or(ids.len())];
        assert_eq!(result["memory_ids"], json!(expected));
        assert_eq!(result["count"], expected.len());
    }
}
