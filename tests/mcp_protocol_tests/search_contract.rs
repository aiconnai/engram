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
