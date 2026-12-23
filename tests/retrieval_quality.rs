//! Deterministic retrieval-quality evaluation over frozen synthetic corpora.
//!
//! Two corpora live under `tests/fixtures/retrieval_quality/`:
//!
//! - `corpus.json` (v1) is the original frozen smoke corpus. It is evaluated in
//!   strict mode (every relevant memory must be retrieved) and compared byte for
//!   byte with `baseline.json`; its metrics are 1.0 by construction and prove
//!   plumbing, not retrieval quality on customer-like data.
//! - `candidate_corpus.json` (v2) is the candidate-evaluation corpus: PT/EN,
//!   typos, negation, ambiguous entities, duplicates, daily/transcript filtering
//!   and workspace isolation. It is evaluated in report mode: isolation/filter
//!   violations are hard failures, missed relevant memories are reported as
//!   metrics. `candidate_retrieval_metrics` prints one machine-readable line
//!   consumed by `scripts/run-quality-candidate.py`.
//!
//! Owner ruling #152: document ingestion limits are character based and
//! independent of tokens; this evaluation never tokenizes content for budgets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

use engram::embedding::{create_embedder, persist_computed_embedding, EmbeddingCache};
use engram::mcp::handlers::{self, HandlerContext};
use engram::search::{AdaptiveCacheConfig, FuzzyEngine, SearchConfig, SearchResultCache};
use engram::storage::queries::create_memory;
use engram::storage::Storage;
use engram::types::{CreateMemoryInput, EmbeddingConfig, MemoryTier, MemoryType};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const CORPUS_JSON: &str = include_str!("fixtures/retrieval_quality/corpus.json");
const CANDIDATE_CORPUS_JSON: &str =
    include_str!("fixtures/retrieval_quality/candidate_corpus.json");
const BASELINE_JSON: &str = include_str!("fixtures/retrieval_quality/baseline.json");
const CANDIDATE_FLOORS_JSON: &str = include_str!("../docs/quality/candidate-floors.json");

#[derive(Clone, Deserialize)]
struct Corpus {
    schema_version: String,
    name: String,
    version: String,
    license: String,
    source: String,
    deterministic_seed: u64,
    #[serde(default)]
    labeling: Option<Labeling>,
    memories: Vec<FixtureMemory>,
    queries: Vec<FixtureQuery>,
}

#[derive(Clone, Deserialize)]
struct Labeling {
    authored_by: String,
    labels_frozen_before_first_measurement: bool,
    human_review: String,
    review_status: String,
}

#[derive(Clone, Deserialize)]
struct FixtureMemory {
    key: String,
    workspace: String,
    content: String,
    #[serde(default)]
    memory_type: Option<String>,
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Clone, Deserialize)]
struct FixtureQuery {
    key: String,
    query: String,
    workspace: String,
    #[serde(default)]
    fuzzy: bool,
    relevance: BTreeMap<String, u8>,
    #[serde(default)]
    forbidden_workspaces: Vec<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    include_transcripts: bool,
    /// Hard invariant: a memory that must never be returned for this query.
    #[serde(default)]
    forbidden_keys: Vec<String>,
    /// Soft diagnostic (negation, ambiguity): counted and reported, never gated.
    #[serde(default)]
    discouraged_keys: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct Metrics {
    #[serde(rename = "recall@10")]
    recall_at_10: f64,
    mrr: f64,
    #[serde(rename = "ndcg@10")]
    ndcg_at_10: f64,
}

#[derive(Serialize)]
struct Baseline<'a> {
    schema_version: &'a str,
    source_revision: &'a str,
    generated_at: &'a str,
    deterministic_seed: u64,
    corpus: BaselineCorpus<'a>,
    metrics: Metrics,
    benchmark_evidence: BenchmarkEvidence<'a>,
}

#[derive(Serialize)]
struct BaselineCorpus<'a> {
    name: &'a str,
    version: &'a str,
    fixture_path: &'a str,
    schema: FixtureSchema,
    memory_count: usize,
    query_count: usize,
}

#[derive(Serialize)]
struct FixtureSchema {
    memory_fields: [&'static str; 3],
    query_fields: [&'static str; 5],
    relevance_fields: [&'static str; 2],
}

#[derive(Serialize)]
struct BenchmarkEvidence<'a> {
    criterion_baseline: &'a str,
    dream_eval_runbook: &'a str,
}

fn context() -> HandlerContext {
    let embedder = create_embedder(&EmbeddingConfig::default()).expect("deterministic embedder");
    HandlerContext {
        storage: Storage::open_in_memory().expect("in-memory storage"),
        embedder: embedder.clone(),
        fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
        search_config: SearchConfig::default(),
        realtime: None,
        embedding_cache: Arc::new(EmbeddingCache::default()),
        search_cache: Arc::new(SearchResultCache::new(AdaptiveCacheConfig::default())),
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

/// How fixture memories are indexed before querying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// FTS5/BM25 only: no embeddings are stored (what the v1 evaluation measures).
    Lexical,
    /// Deterministic TF-IDF embeddings are stored, so hybrid search runs.
    HybridTfidf,
}

impl Mode {
    const ALL: [Mode; 2] = [Mode::Lexical, Mode::HybridTfidf];

    fn name(self) -> &'static str {
        match self {
            Mode::Lexical => "lexical_fts5",
            Mode::HybridTfidf => "hybrid_tfidf",
        }
    }
}

#[derive(Debug, Clone)]
struct QueryOutcome {
    category: String,
    recall: f64,
    reciprocal_rank: f64,
    ndcg: f64,
    discouraged_hits: usize,
    discouraged_total: usize,
}

struct EvalReport {
    metrics: Metrics,
    outcomes: Vec<QueryOutcome>,
    /// Hard invariant failures (workspace/tier/transcript leaks, search errors).
    violations: Vec<String>,
    /// Queries that did not retrieve every relevant memory in the top 10.
    misses: Vec<String>,
}

/// Evaluation of raw retrieval (`rerank: false`), which the committed baseline
/// and floors were measured with.
fn evaluate_report(corpus: &Corpus, mode: Mode) -> EvalReport {
    evaluate_report_with_rerank(corpus, mode, false)
}

/// Store and index the fixture memories. Returns the fixture key of each ID.
fn load_corpus(ctx: &HandlerContext, corpus: &Corpus, mode: Mode) -> BTreeMap<i64, String> {
    let mut ids = BTreeMap::new();
    // The TF-IDF embedder sums in `HashMap` order, so embedding the same text
    // twice may differ in the last bit and break the tie between duplicates.
    let mut embeddings: HashMap<&str, Vec<f32>> = HashMap::new();

    for memory in &corpus.memories {
        let memory_type = memory
            .memory_type
            .as_deref()
            .map(|raw| MemoryType::from_str(raw).expect("fixture memory_type must be valid"))
            .unwrap_or_default();
        let tier = memory
            .tier
            .as_deref()
            .map(|raw| MemoryTier::from_str(raw).expect("fixture tier must be valid"))
            .unwrap_or_default();
        let created = ctx
            .storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: memory.content.clone(),
                        workspace: Some(memory.workspace.clone()),
                        memory_type,
                        tier,
                        ..Default::default()
                    },
                )
            })
            .expect("fixture memory must be valid");
        if mode == Mode::HybridTfidf {
            let content = memory.content.as_str();
            let vector = embeddings.entry(content).or_insert_with(|| {
                ctx.embedder
                    .embed(content)
                    .expect("deterministic embedding")
            });
            let model = ctx.embedder.model_name().to_owned();
            ctx.storage
                .with_transaction(|conn| {
                    persist_computed_embedding(conn, created.id, content, vector, &model)
                })
                .expect("fixture embedding must persist");
        }
        ids.insert(created.id, memory.key.clone());
        ctx.fuzzy_engine.lock().add_to_vocabulary(&memory.content);
    }
    ids
}

/// The query text to search for: typo-corrected when the fixture asks for it.
fn effective_query(ctx: &HandlerContext, query: &FixtureQuery) -> String {
    if !query.fuzzy {
        return query.query.clone();
    }
    ctx.fuzzy_engine
        .lock()
        .correct_query(&query.query)
        .corrected_query
        .unwrap_or_else(|| query.query.clone())
}

/// Fraction of the relevant memories that are among the first `k` results.
fn recall_at(query: &FixtureQuery, ranked: &[&str], k: usize) -> f64 {
    let found = ranked
        .iter()
        .take(k)
        .filter(|key| query.relevance.contains_key(**key))
        .count();
    found as f64 / query.relevance.len() as f64
}

/// Reciprocal rank of the first relevant memory in `ranked`, 0.0 if none.
fn reciprocal_rank_of(query: &FixtureQuery, ranked: &[&str]) -> f64 {
    ranked
        .iter()
        .position(|key| query.relevance.contains_key(*key))
        .map_or(0.0, |rank| 1.0 / (rank + 1) as f64)
}

/// nDCG with gain `2^grade - 1` over the first `k` results.
fn ndcg_at(query: &FixtureQuery, ranked: &[&str], k: usize) -> f64 {
    let gain =
        |rank: usize, grade: u8| (2_f64.powf(f64::from(grade)) - 1.0) / ((rank + 2) as f64).log2();
    let dcg: f64 = ranked
        .iter()
        .take(k)
        .enumerate()
        .map(|(rank, key)| gain(rank, *query.relevance.get(*key).unwrap_or(&0)))
        .sum();
    let mut grades: Vec<u8> = query.relevance.values().copied().collect();
    grades.sort_unstable_by(|a, b| b.cmp(a));
    let ideal: f64 = grades
        .iter()
        .take(k)
        .enumerate()
        .map(|(rank, grade)| gain(rank, *grade))
        .sum();
    // `+ 0.0` normalizes the negative zero produced by an empty float sum.
    if ideal == 0.0 {
        0.0
    } else {
        dcg / ideal + 0.0
    }
}

/// `rerank: true` measures what clients get by default (heuristic strategy).
fn evaluate_report_with_rerank(corpus: &Corpus, mode: Mode, rerank: bool) -> EvalReport {
    let ctx = context();
    let ids = load_corpus(&ctx, corpus, mode);

    let key_workspace: HashMap<&str, &str> = corpus
        .memories
        .iter()
        .map(|memory| (memory.key.as_str(), memory.workspace.as_str()))
        .collect();

    let mut violations = Vec::new();
    let mut misses = Vec::new();
    let mut outcomes = Vec::new();
    let mut recall_sum = 0.0;
    let mut reciprocal_rank_sum = 0.0;
    let mut ndcg_sum = 0.0;

    for query in &corpus.queries {
        let mut params = json!({
            "query": effective_query(&ctx, query),
            "workspace": query.workspace,
            "limit": 10,
            "rerank": rerank,
            "skip_cache": true
        });
        if let Some(tier) = &query.tier {
            params["tier"] = json!(tier);
        }
        if query.include_transcripts {
            params["include_transcripts"] = json!(true);
        }
        let response = handlers::dispatch(&ctx, "memory_search", params);
        let results = result_array(&response).unwrap_or_else(|| {
            violations.push(format!("{}: search returned {response}", query.key));
            &[]
        });

        let ranked: Vec<(String, String)> = results
            .iter()
            .filter_map(|result| {
                let memory = result.get("memory")?;
                let id = memory.get("id")?.as_i64()?;
                let workspace = memory.get("workspace")?.as_str()?.to_owned();
                Some((ids.get(&id)?.clone(), workspace))
            })
            .collect();

        for (key, workspace) in &ranked {
            if query
                .forbidden_workspaces
                .iter()
                .any(|item| item == workspace)
            {
                violations.push(format!(
                    "{}: forbidden workspace {workspace} leaked through result {key}",
                    query.key
                ));
            }
            if query.forbidden_keys.iter().any(|item| item == key) {
                violations.push(format!(
                    "{}: forbidden memory {key} returned (workspace {workspace})",
                    query.key
                ));
            }
            if let Some(expected) = key_workspace.get(key.as_str()) {
                if *expected != workspace {
                    violations.push(format!(
                        "{}: result {key} reported workspace {workspace}, fixture says {expected}",
                        query.key
                    ));
                }
            }
        }

        let relevant: HashSet<&str> = query.relevance.keys().map(String::as_str).collect();
        let found = ranked
            .iter()
            .take(10)
            .filter(|(key, _)| relevant.contains(key.as_str()))
            .count();
        if found != relevant.len() {
            misses.push(format!(
                "{}: retrieved {found}/{} relevant memories; ranking={ranked:?}",
                query.key,
                relevant.len()
            ));
        }
        let keys: Vec<&str> = ranked.iter().map(|(key, _)| key.as_str()).collect();
        let recall = recall_at(query, &keys, 10);
        recall_sum += recall;
        let reciprocal_rank = reciprocal_rank_of(query, &keys);
        reciprocal_rank_sum += reciprocal_rank;
        let ndcg = ndcg_at(query, &keys, 10);
        ndcg_sum += ndcg;

        let discouraged_hits = ranked
            .iter()
            .take(10)
            .filter(|(key, _)| query.discouraged_keys.iter().any(|item| item == key))
            .count();
        outcomes.push(QueryOutcome {
            category: query
                .category
                .clone()
                .unwrap_or_else(|| "uncategorized".to_owned()),
            recall,
            reciprocal_rank,
            ndcg,
            discouraged_hits,
            discouraged_total: query.discouraged_keys.len(),
        });
    }

    let count = corpus.queries.len() as f64;
    EvalReport {
        metrics: Metrics {
            recall_at_10: recall_sum / count,
            mrr: reciprocal_rank_sum / count,
            ndcg_at_10: ndcg_sum / count,
        },
        outcomes,
        violations,
        misses,
    }
}

/// Strict evaluation used by the frozen v1 corpus: any violation or missed
/// relevant memory is an error.
fn evaluate(corpus: &Corpus) -> Result<Metrics, Vec<String>> {
    let report = evaluate_report(corpus, Mode::Lexical);
    let mut errors = report.violations;
    errors.extend(report.misses);
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(report.metrics)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Per-category aggregate of the per-query outcomes (diagnostic, not gated).
fn category_breakdown(outcomes: &[QueryOutcome]) -> Value {
    let mut grouped: BTreeMap<&str, Vec<&QueryOutcome>> = BTreeMap::new();
    for outcome in outcomes {
        grouped
            .entry(outcome.category.as_str())
            .or_default()
            .push(outcome);
    }
    let mut out = serde_json::Map::new();
    for (category, items) in grouped {
        let n = items.len() as f64;
        let mean = |f: fn(&QueryOutcome) -> f64| items.iter().map(|o| f(o)).sum::<f64>() / n;
        out.insert(
            category.to_owned(),
            json!({
                "queries": items.len(),
                "recall@10": mean(|o| o.recall),
                "mrr": mean(|o| o.reciprocal_rank),
                "ndcg@10": mean(|o| o.ndcg),
            }),
        );
    }
    Value::Object(out)
}

/// Fraction of discouraged (negated / ambiguous-sibling) memories that reached
/// the top 10, over all discouraged memories declared by the corpus.
fn discouraged_hit_rate(outcomes: &[QueryOutcome]) -> Value {
    let total: usize = outcomes.iter().map(|o| o.discouraged_total).sum();
    let hits: usize = outcomes.iter().map(|o| o.discouraged_hits).sum();
    json!({
        "discouraged_declared": total,
        "discouraged_returned_top10": hits,
        "rate": if total == 0 { 0.0 } else { hits as f64 / total as f64 },
    })
}

fn result_array(response: &Value) -> Option<&[Value]> {
    response
        .as_array()
        .or_else(|| response.get("results")?.as_array())
        .map(Vec::as_slice)
}

#[test]
fn frozen_corpus_matches_byte_identical_baseline() {
    let corpus: Corpus = serde_json::from_str(CORPUS_JSON).expect("valid corpus fixture");
    assert_eq!(corpus.schema_version, "engram.retrieval-corpus.v1");
    assert_eq!(corpus.license, "CC0-1.0");
    assert!(corpus.source.contains("no private data or PII"));

    let metrics = evaluate(&corpus).unwrap_or_else(|errors| panic!("{}", errors.join("\n")));
    let baseline = Baseline {
        schema_version: "engram.quality-baseline.v1",
        source_revision: "81be152c713230c082901899e6880579fcedabb3",
        generated_at: "2026-07-12T00:00:00Z",
        deterministic_seed: corpus.deterministic_seed,
        corpus: BaselineCorpus {
            name: &corpus.name,
            version: &corpus.version,
            fixture_path: "tests/fixtures/retrieval_quality/corpus.json",
            schema: FixtureSchema {
                memory_fields: ["key", "workspace", "content"],
                query_fields: ["key", "query", "workspace", "fuzzy", "forbidden_workspaces"],
                relevance_fields: ["memory_key", "grade"],
            },
            memory_count: corpus.memories.len(),
            query_count: corpus.queries.len(),
        },
        metrics,
        benchmark_evidence: BenchmarkEvidence {
            criterion_baseline: "benches/results/benchmark_baseline.txt",
            dream_eval_runbook: "docs/DREAM_SNAPSHOT_EVALS.md",
        },
    };
    let emitted = serde_json::to_string_pretty(&baseline).expect("serialize baseline") + "\n";
    assert_eq!(
        emitted, BASELINE_JSON,
        "regenerate and review baseline drift"
    );
    println!("{emitted}");
}

#[test]
fn evaluator_reports_missing_relevant_memory() {
    let mut corpus: Corpus = serde_json::from_str(CORPUS_JSON).expect("valid corpus fixture");
    corpus.memories.retain(|memory| memory.key != "exact-rust");
    let errors = evaluate(&corpus).expect_err("missing relevant memory must fail");
    assert!(errors
        .iter()
        .any(|error| error.contains("exact: retrieved 0/1")));
}

#[test]
fn evaluator_reports_cross_workspace_leak() {
    let mut corpus: Corpus = serde_json::from_str(CORPUS_JSON).expect("valid corpus fixture");
    let isolation = corpus
        .queries
        .iter_mut()
        .find(|query| query.key == "workspace-isolation")
        .expect("workspace isolation query");
    isolation.workspace = "alpha".to_owned();
    isolation.query = "Orchid launch".to_owned();
    isolation
        .relevance
        .insert("workspace-alpha-distractor".to_owned(), 1);
    let errors = evaluate(&corpus).expect_err("forbidden workspace must fail");
    assert!(errors
        .iter()
        .any(|error| error.contains("forbidden workspace alpha leaked")));
}

// ---------------------------------------------------------------------------
// Candidate corpus (v2): well-formedness, evaluator behavior, runner output.
// ---------------------------------------------------------------------------

const REQUIRED_CATEGORIES: [&str; 10] = [
    "exact",
    "paraphrase",
    "accent",
    "typo",
    "negation",
    "ambiguous_entity",
    "duplicates",
    "daily_filter",
    "transcript_filter",
    "workspace_isolation",
];

fn candidate_corpus() -> Corpus {
    serde_json::from_str(CANDIDATE_CORPUS_JSON).expect("valid candidate corpus")
}

#[test]
fn candidate_corpus_is_well_formed_and_covers_required_categories() {
    let corpus = candidate_corpus();
    assert_eq!(corpus.schema_version, "engram.retrieval-corpus.v2");
    assert_eq!(corpus.license, "CC0-1.0");
    assert!(corpus.source.contains("no private data or PII"));

    let labeling = corpus.labeling.as_ref().expect("labeling provenance");
    assert!(labeling.labels_frozen_before_first_measurement);
    assert!(labeling.authored_by.starts_with("LLM"));
    // An LLM-authored label set must never be recorded as human-reviewed.
    assert_eq!(labeling.human_review, "none");
    assert_eq!(labeling.review_status, "llm-authored-not-human-reviewed");

    let mut memory_keys = HashSet::new();
    for memory in &corpus.memories {
        assert!(
            memory_keys.insert(memory.key.as_str()),
            "duplicate memory key {}",
            memory.key
        );
    }
    let workspaces: HashSet<&str> = corpus
        .memories
        .iter()
        .map(|m| m.workspace.as_str())
        .collect();
    let by_key: HashMap<&str, &FixtureMemory> = corpus
        .memories
        .iter()
        .map(|m| (m.key.as_str(), m))
        .collect();

    let mut query_keys = HashSet::new();
    let mut categories = HashSet::new();
    let mut languages = HashSet::new();
    for query in &corpus.queries {
        assert!(
            query_keys.insert(query.key.as_str()),
            "duplicate query key {}",
            query.key
        );
        assert!(
            workspaces.contains(query.workspace.as_str()),
            "{}: unknown workspace",
            query.key
        );
        assert!(!query.relevance.is_empty(), "{}: no relevance", query.key);
        categories.insert(query.category.clone().expect("every query has a category"));
        languages.insert(
            query
                .language
                .clone()
                .expect("every query declares a language"),
        );
        for key in query
            .relevance
            .keys()
            .chain(&query.forbidden_keys)
            .chain(&query.discouraged_keys)
        {
            assert!(
                by_key.contains_key(key.as_str()),
                "{}: unknown key {key}",
                query.key
            );
        }
        // Labels must be reachable under the query's own filters: a relevant
        // memory in another workspace/tier or hidden transcript is a label bug.
        for key in query.relevance.keys() {
            let memory = by_key[key.as_str()];
            assert_eq!(
                memory.workspace, query.workspace,
                "{}: relevant {key} lives in another workspace",
                query.key
            );
            if let Some(tier) = &query.tier {
                let memory_tier = memory.tier.as_deref().unwrap_or("permanent");
                let memory_tier = if memory.memory_type.as_deref() == Some("transcript_chunk")
                    && memory.tier.is_none()
                {
                    "daily"
                } else {
                    memory_tier
                };
                assert_eq!(
                    memory_tier, tier,
                    "{}: relevant {key} not in tier {tier}",
                    query.key
                );
            }
            if memory.memory_type.as_deref() == Some("transcript_chunk") {
                assert!(
                    query.include_transcripts,
                    "{}: relevant transcript {key} needs include_transcripts",
                    query.key
                );
            }
        }
        for key in query.relevance.keys().chain(&query.discouraged_keys) {
            assert!(
                !query.forbidden_keys.contains(key),
                "{}: {key} is both wanted/discouraged and forbidden",
                query.key
            );
        }
    }
    for required in REQUIRED_CATEGORIES {
        assert!(
            categories.contains(required),
            "candidate corpus lacks category {required}"
        );
    }
    assert!(languages.contains("pt") && languages.contains("en"));
    let mem_languages: HashSet<&str> = corpus
        .memories
        .iter()
        .map(|m| {
            m.language
                .as_deref()
                .expect("every memory declares a language")
        })
        .collect();
    assert_eq!(mem_languages, HashSet::from(["pt", "en"]));
    // Exact duplicate content must exist (duplicates category is real).
    let mut contents = HashSet::new();
    assert!(
        corpus
            .memories
            .iter()
            .any(|m| !contents.insert((&m.workspace, &m.content))),
        "no exact duplicate memory in the candidate corpus"
    );
    assert!(corpus.memories.len() >= 40 && corpus.queries.len() >= 40);
}

#[test]
fn candidate_evaluator_reports_isolation_leak_as_violation() {
    let mut corpus = candidate_corpus();
    let query = corpus
        .queries
        .iter_mut()
        .find(|q| q.key == "q-iso-orchid-globex")
        .expect("isolation query");
    // Declare the query's own workspace forbidden: every result is a leak.
    query.forbidden_workspaces = vec!["globex".to_owned()];
    let report = evaluate_report(&corpus, Mode::Lexical);
    assert!(report
        .violations
        .iter()
        .any(|error| error.contains("forbidden workspace globex leaked")));
}

#[test]
fn candidate_evaluator_reports_missing_relevant_memory_as_miss_not_violation() {
    let mut corpus = candidate_corpus();
    corpus.memories.retain(|m| m.key != "acme-rust-ci");
    let report = evaluate_report(&corpus, Mode::Lexical);
    assert!(report
        .misses
        .iter()
        .any(|miss| miss.contains("q-en-exact-ci: retrieved 0/1")));
    assert!(report.violations.is_empty(), "{:?}", report.violations);
    let baseline = evaluate_report(&candidate_corpus(), Mode::Lexical);
    assert!(report.metrics.recall_at_10 < baseline.metrics.recall_at_10);
}

#[test]
fn candidate_evaluation_is_deterministic() {
    let corpus = candidate_corpus();
    for mode in Mode::ALL {
        for rerank in [false, true] {
            let first = evaluate_report_with_rerank(&corpus, mode, rerank);
            let second = evaluate_report_with_rerank(&corpus, mode, rerank);
            assert_eq!(
                first.metrics,
                second.metrics,
                "{} drifted (rerank={rerank})",
                mode.name()
            );
        }
    }
}

/// Accepted floors for `corpus` and `mode` from `docs/quality/candidate-floors.json`.
fn accepted_floors(corpus: &Corpus, mode: Mode) -> Metrics {
    let document: Value = serde_json::from_str(CANDIDATE_FLOORS_JSON).expect("valid floors");
    let entry = document["corpora"]
        .as_array()
        .expect("floors corpora")
        .iter()
        .find(|entry| entry["name"] == corpus.name && entry["version"] == corpus.version)
        .expect("floors entry for the corpus");
    let floor = |metric: &str| {
        entry["floors"][mode.name()][metric]
            .as_f64()
            .unwrap_or_else(|| panic!("{}: missing floor {metric}", mode.name()))
    };
    Metrics {
        recall_at_10: floor("recall@10"),
        mrr: floor("mrr"),
        ndcg_at_10: floor("ndcg@10"),
    }
}

/// The default mode (`rerank: true`) must not rank worse than raw retrieval.
///
/// The floors are the ones accepted for `rerank: false`, reused as a lower
/// bound: they are not measurements of the reranked mode. Calibrate dedicated
/// floors from the metrics this test prints (`--nocapture`).
#[test]
fn default_rerank_does_not_regress_retrieval_quality() {
    const TOLERANCE: f64 = 1e-9;

    let mut failures = Vec::new();
    for corpus_json in [CORPUS_JSON, CANDIDATE_CORPUS_JSON] {
        let corpus: Corpus = serde_json::from_str(corpus_json).expect("valid corpus fixture");
        for mode in Mode::ALL {
            let raw = evaluate_report(&corpus, mode).metrics;
            let report = evaluate_report_with_rerank(&corpus, mode, true);
            let reranked = report.metrics;
            let floors = accepted_floors(&corpus, mode);
            let label = format!("{} [{}]", corpus.name, mode.name());
            println!("{label}: rerank=false {raw:?}; rerank=true {reranked:?}");

            failures.extend(report.violations.iter().map(|v| format!("{label}: {v}")));
            for (source, bound) in [("rerank=false", raw), ("floor", floors)] {
                for (metric, observed, minimum) in [
                    ("mrr", reranked.mrr, bound.mrr),
                    ("ndcg@10", reranked.ndcg_at_10, bound.ndcg_at_10),
                ] {
                    if observed + TOLERANCE < minimum {
                        failures.push(format!(
                            "{label}: {metric} {observed} is below {source} {minimum}"
                        ));
                    }
                }
            }
            if reranked.recall_at_10 + TOLERANCE < floors.recall_at_10 {
                failures.push(format!(
                    "{label}: recall@10 {} is below floor {}",
                    reranked.recall_at_10, floors.recall_at_10
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A client threshold calibrated on reranked scores must also fit searches with
/// one or two hits, which keep the retrieval order.
#[test]
fn small_result_sets_share_the_reranked_score_scale() {
    let ctx = context();
    for hits in 1..=3 {
        for index in 0..hits {
            ctx.storage
                .with_transaction(|conn| {
                    create_memory(
                        conn,
                        &CreateMemoryInput {
                            content: format!("scaleprobe entry{}", " filler".repeat(index)),
                            workspace: Some(format!("scale-{hits}")),
                            ..Default::default()
                        },
                    )
                })
                .expect("probe memory must be valid");
        }
    }
    let search = |hits: usize, extra: Value| {
        let mut params = json!({
            "query": "scaleprobe",
            "workspace": format!("scale-{hits}"),
            "limit": 10,
            "explain": true,
            "skip_cache": true
        });
        for (key, value) in extra.as_object().expect("argument object") {
            params[key] = value.clone();
        }
        let response = handlers::dispatch(&ctx, "memory_search", params);
        let results = result_array(&response)
            .unwrap_or_else(|| panic!("search returned {response}"))
            .to_vec();
        assert_eq!(results.len(), hits, "{response}");
        results
    };
    let ids = |results: &[Value]| -> Vec<i64> {
        results
            .iter()
            .map(|result| result["memory"]["id"].as_i64().expect("memory id"))
            .collect()
    };

    // Bounds of the first score: 0.6 is the weight of the normalized original
    // score; three first places in the multi-signal fusion add up to 2/61.
    for (strategy, lowest, highest) in [("heuristic", 0.6, 1.0), ("multi_signal", 0.032, 0.0328)] {
        for hits in 1..=3 {
            let label = format!("{strategy} with {hits} hits");
            let results = search(hits, json!({ "rerank_strategy": strategy }));
            let scores: Vec<f64> = results
                .iter()
                .map(|result| result["score"].as_f64().expect("score"))
                .collect();

            assert!(
                (lowest..=highest).contains(&scores[0]),
                "{label}: {scores:?}"
            );
            assert!(
                scores.windows(2).all(|pair| pair[0] >= pair[1]),
                "{label}: {scores:?}"
            );
            for result in &results {
                assert_eq!(
                    result["rerank_info"]["final_score"], result["score"],
                    "{label}"
                );
            }
            if hits < 3 {
                let raw = search(hits, json!({ "rerank": false }));
                assert_eq!(ids(&results), ids(&raw), "{label}: order");
            }
        }
    }
}

/// Near-equal keyword hits must not be driven apart by reranking, and a third
/// hit must not change the scores of the first two.
#[test]
fn close_keyword_hits_keep_close_scores_after_reranking() {
    let ctx = context();
    let create = |workspace: &str, content: String| {
        ctx.storage
            .with_transaction(|conn| {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content,
                        workspace: Some(workspace.to_owned()),
                        ..Default::default()
                    },
                )
            })
            .expect("probe memory must be valid");
    };
    // BM25 separates hits only if the term is rare in the whole index
    for index in 0..20 {
        create("noise", format!("background note number {index}"));
    }
    for (workspace, fillers) in [("pair", &[0, 1][..]), ("trio", &[0, 1, 20][..])] {
        for &count in fillers {
            let content = format!("closeprobe entry{}", " filler".repeat(count));
            create(workspace, content);
        }
    }
    let search = |workspace: &str| -> Vec<(f64, f64)> {
        let params = json!({
            "query": "closeprobe",
            "workspace": workspace,
            "strategy": "keyword",
            "explain": true,
            "skip_cache": true
        });
        let response = handlers::dispatch(&ctx, "memory_search", params);
        result_array(&response)
            .unwrap_or_else(|| panic!("search returned {response}"))
            .iter()
            .map(|result| {
                let raw = &result["rerank_info"]["original_score"];
                let score = &result["score"];
                (raw.as_f64().expect("raw"), score.as_f64().expect("score"))
            })
            .collect()
    };

    let (pair, trio) = (search("pair"), search("trio"));
    assert_eq!((pair.len(), trio.len()), (2, 3), "{pair:?} {trio:?}");
    let [(best_raw, best), (close_raw, close)] = [pair[0], pair[1]];
    assert!(best_raw > close_raw, "distinct search scores: {pair:?}");
    assert!(close_raw > 0.95 * best_raw, "close search scores: {pair:?}");
    assert!(best >= close && close > 0.95 * best, "{pair:?}");
    for (alone, with_third) in pair.iter().zip(&trio) {
        assert!((alone.1 - with_third.1).abs() < 1e-6, "{pair:?} {trio:?}");
    }
}

// ---------------------------------------------------------------------------
// Ranking comparison between two source revisions (finding F).
// ---------------------------------------------------------------------------

/// One `DEF_METRICS` line. Every list keeps rank or corpus order.
#[derive(Serialize)]
struct DefLine<'a> {
    schema: &'static str,
    corpus: &'a str,
    version: &'a str,
    corpus_sha256: String,
    mode: &'static str,
    memories: usize,
    queries: usize,
    /// Queries with enough results (3) for the reranker to reorder them.
    reorderable: usize,
    /// Queries with an entity boost in the returned results.
    entity_boosted: usize,
    /// Queries that return another workspace's memory once the filter is off.
    foreign_competitors: usize,
    metrics: BTreeMap<&'static str, f64>,
    results: Vec<DefQuery<'a>>,
}

#[derive(Serialize)]
struct DefQuery<'a> {
    query: &'a str,
    /// Strategy that ran; `None` if nothing was found.
    strategy: Option<String>,
    /// Fixture keys in final order, at most 10.
    ids: Vec<&'a str>,
    /// Same search with `rerank: false`. If this differs between revisions,
    /// retrieval changed too and `ids` cannot be attributed to the reranker.
    raw_ids: Vec<&'a str>,
    /// Members of `ids` with an entity boost. If this differs, entity matching
    /// changed too.
    entity_ids: Vec<&'a str>,
    metrics: BTreeMap<&'static str, f64>,
}

/// Fail on label or isolation setups that would make the metrics meaningless.
fn assert_corpus_is_evaluable(corpus: &Corpus) {
    assert!(!corpus.memories.is_empty() && !corpus.queries.is_empty());
    let workspaces: HashMap<&str, &str> = corpus
        .memories
        .iter()
        .map(|memory| (memory.key.as_str(), memory.workspace.as_str()))
        .collect();
    assert_eq!(workspaces.len(), corpus.memories.len(), "duplicate keys");
    for query in &corpus.queries {
        let workspace = query.workspace.as_str();
        assert!(!query.relevance.is_empty(), "{}: no labels", query.key);
        for key in query.relevance.keys() {
            assert_eq!(
                workspaces.get(key.as_str()),
                Some(&workspace),
                "{}: labeled memory {key} is not in the queried workspace",
                query.key
            );
        }
        assert!(
            workspaces.values().any(|other| *other != workspace),
            "{}: no other workspace to isolate from",
            query.key
        );
    }
}

/// `memory_search` hits. `workspace: None` searches every workspace.
fn def_search(
    ctx: &HandlerContext,
    query: &FixtureQuery,
    mode: Mode,
    workspace: Option<&str>,
    rerank: bool,
) -> Vec<Value> {
    let mut params = json!({
        "query": effective_query(ctx, query),
        "limit": 10,
        "rerank": rerank,
        "explain": true,
        "skip_cache": true
    });
    if mode == Mode::Lexical {
        // The automatic choice would fuse BM25 with an empty vector list, or
        // run an empty vector search for long queries.
        params["strategy"] = json!("keyword");
    }
    if let Some(workspace) = workspace {
        params["workspace"] = json!(workspace);
    }
    if let Some(tier) = &query.tier {
        params["tier"] = json!(tier);
    }
    if query.include_transcripts {
        params["include_transcripts"] = json!(true);
    }
    let response = handlers::dispatch(ctx, "memory_search", params);
    if rerank {
        assert_eq!(response["reranked"], json!(true), "{response}");
        assert_eq!(response["strategy"], json!("Heuristic"), "{response}");
    }
    result_array(&response)
        .unwrap_or_else(|| panic!("{}: search returned {response}", query.key))
        .to_vec()
}

/// The reranker scored every hit, and recency separated none of them: the
/// fixtures are created together, so their age in whole days is equal and the
/// clock cannot influence the order.
///
/// Sets below 3 results are exempt, since revisions may score them differently.
fn assert_rerank_applied(query: &FixtureQuery, hits: &[Value]) {
    let number = |hit: &Value, pointer: &str| {
        hit.pointer(pointer)
            .and_then(Value::as_f64)
            .unwrap_or_else(|| panic!("{}: no number at {pointer} in {hit}", query.key))
    };
    if hits.len() < 3 {
        return;
    }
    let recency = number(&hits[0], "/rerank_info/components/recency");
    for hit in hits {
        assert!(
            number(hit, "/rerank_info/rerank_score") > 0.0,
            "{}: hit was not reranked: {hit}",
            query.key
        );
        assert_eq!(
            number(hit, "/rerank_info/final_score"),
            number(hit, "/score")
        );
        assert_eq!(
            number(hit, "/rerank_info/components/recency"),
            recency,
            "{}: recency is not neutral",
            query.key
        );
    }
}

fn hit_workspace(hit: &Value) -> &str {
    hit["memory"]["workspace"].as_str().expect("hit workspace")
}

/// Fixture keys of `hits`, which must all belong to the queried workspace.
fn isolated_keys<'a>(
    ids: &'a BTreeMap<i64, String>,
    corpus: &Corpus,
    query: &FixtureQuery,
    hits: &[Value],
) -> Vec<&'a str> {
    hits.iter()
        .map(|hit| {
            let id = hit["memory"]["id"].as_i64().expect("hit id");
            let key = ids.get(&id).expect("hit must be a fixture memory");
            let stored = corpus.memories.iter().find(|memory| memory.key == *key);
            assert!(
                hit_workspace(hit) == query.workspace
                    && stored.is_some_and(|memory| memory.workspace == query.workspace),
                "{}: {key} leaked from another workspace",
                query.key
            );
            key.as_str()
        })
        .collect()
}

/// Evaluate one corpus in one mode and serialize its `DEF_METRICS` line.
///
/// Entities are linked with `memory_extract_entities`, as a client would do:
/// creating a memory links none, and without links the entity boost, which
/// competes with the normalized search score, would never apply.
fn def_metrics_line(corpus_json: &str, mode: Mode) -> String {
    let corpus: Corpus = serde_json::from_str(corpus_json).expect("valid corpus fixture");
    assert_corpus_is_evaluable(&corpus);
    let ctx = context();
    let ids = load_corpus(&ctx, &corpus, mode);
    let mut entities = 0;
    for id in ids.keys() {
        let response = handlers::dispatch(&ctx, "memory_extract_entities", json!({ "id": id }));
        entities += response["entities_found"]
            .as_u64()
            .unwrap_or_else(|| panic!("entity extraction returned {response}"));
    }
    assert!(entities > 0, "{}: no entity was linked", corpus.name);

    let mut results = Vec::new();
    let mut totals: BTreeMap<&'static str, f64> = BTreeMap::new();
    let (mut reorderable, mut entity_boosted, mut foreign_competitors) = (0, 0, 0);
    let mut vectors_used = false;
    for query in &corpus.queries {
        let workspace = Some(query.workspace.as_str());
        let hits = def_search(&ctx, query, mode, workspace, true);
        assert_rerank_applied(query, &hits);
        let raw_hits = def_search(&ctx, query, mode, workspace, false);
        let unfiltered = def_search(&ctx, query, mode, None, true);

        let ranked = isolated_keys(&ids, &corpus, query, &hits);
        let entity_ids: Vec<&str> = hits
            .iter()
            .zip(&ranked)
            .filter(|(hit, _)| {
                hit["rerank_info"]["components"]["entity_linked"]
                    .as_f64()
                    .is_some_and(|score| score > 0.0)
            })
            .map(|(_, key)| *key)
            .collect();
        vectors_used |= hits
            .iter()
            .any(|hit| hit["match_info"]["semantic_score"].is_number());
        reorderable += usize::from(hits.len() >= 3);
        entity_boosted += usize::from(!entity_ids.is_empty());
        foreign_competitors += usize::from(
            unfiltered
                .iter()
                .any(|hit| hit_workspace(hit) != query.workspace),
        );

        let metrics = BTreeMap::from([
            ("mrr@10", reciprocal_rank_of(query, &ranked)),
            ("ndcg@10", ndcg_at(query, &ranked, 10)),
            ("ndcg@3", ndcg_at(query, &ranked, 3)),
            ("recall@1", recall_at(query, &ranked, 1)),
            ("recall@10", recall_at(query, &ranked, 10)),
            ("recall@3", recall_at(query, &ranked, 3)),
        ]);
        for (&name, &value) in &metrics {
            assert!(
                (0.0..=1.0 + 1e-9).contains(&value),
                "{}: {name} is {value}",
                query.key
            );
            *totals.entry(name).or_insert(0.0) += value;
        }
        results.push(DefQuery {
            query: &query.key,
            strategy: hits
                .first()
                .and_then(|hit| hit["match_info"]["strategy"].as_str())
                .map(str::to_owned),
            raw_ids: isolated_keys(&ids, &corpus, query, &raw_hits),
            ids: ranked,
            entity_ids,
            metrics,
        });
    }
    assert_eq!(
        vectors_used,
        mode == Mode::HybridTfidf,
        "{} [{}]: unexpected use of embeddings",
        corpus.name,
        mode.name()
    );

    let count = corpus.queries.len() as f64;
    let line = DefLine {
        schema: "engram.def-ranking.v1",
        corpus: &corpus.name,
        version: &corpus.version,
        corpus_sha256: sha256_hex(corpus_json.as_bytes()),
        mode: mode.name(),
        memories: corpus.memories.len(),
        queries: corpus.queries.len(),
        reorderable,
        entity_boosted,
        foreign_competitors,
        metrics: totals
            .into_iter()
            .map(|(name, total)| (name, total / count))
            .collect(),
        results,
    };
    serde_json::to_string(&line).expect("serialize metrics line")
}

/// Prints one `DEF_METRICS <json>` line per corpus and mode, to compare the
/// ranking of two source revisions running this same file (`--nocapture`).
///
/// It measures and never gates quality: only an invalid measurement fails.
#[test]
fn def_ranking_quality() {
    // libtest may leave `test <name> ... ` open on the current line
    println!();
    for corpus_json in [CORPUS_JSON, CANDIDATE_CORPUS_JSON] {
        for mode in Mode::ALL {
            let line = def_metrics_line(corpus_json, mode);
            assert_eq!(
                line,
                def_metrics_line(corpus_json, mode),
                "the evaluation is not deterministic"
            );
            println!("DEF_METRICS {line}");
        }
    }
}

/// Computes the candidate metrics and prints exactly one
/// `ENGRAM_RETRIEVAL_EVAL_JSON=<json>` line for `scripts/run-quality-candidate.py`.
///
/// `ENGRAM_RETRIEVAL_CORPUS` selects the corpus file (default: the candidate
/// corpus compiled in); the corpus hash reported is the hash of the bytes this
/// process actually evaluated. `ENGRAM_CANDIDATE_SHA` and
/// `ENGRAM_CANDIDATE_FEATURES` are echoed so the supervisor can verify that the
/// process saw the candidate it asked for. Hard violations fail the test.
#[test]
fn candidate_retrieval_metrics() {
    let corpus_bytes = match std::env::var("ENGRAM_RETRIEVAL_CORPUS") {
        Ok(path) => std::fs::read(&path).unwrap_or_else(|e| panic!("read corpus {path}: {e}")),
        Err(_) => CANDIDATE_CORPUS_JSON.as_bytes().to_vec(),
    };
    let corpus: Corpus = serde_json::from_slice(&corpus_bytes).expect("valid corpus");
    assert!(
        corpus
            .schema_version
            .starts_with("engram.retrieval-corpus."),
        "unsupported corpus schema {}",
        corpus.schema_version
    );

    let mut modes = serde_json::Map::new();
    let mut failures = Vec::new();
    for mode in Mode::ALL {
        let report = evaluate_report(&corpus, mode);
        failures.extend(
            report
                .violations
                .iter()
                .map(|violation| format!("[{}] {violation}", mode.name())),
        );
        modes.insert(
            mode.name().to_owned(),
            json!({
                "metrics": report.metrics,
                "categories": category_breakdown(&report.outcomes),
                "discouraged": discouraged_hit_rate(&report.outcomes),
                "missed_queries": report.misses.len(),
            }),
        );
    }
    assert!(
        failures.is_empty(),
        "hard retrieval invariants violated:\n{}",
        failures.join("\n")
    );

    let embedder = create_embedder(&EmbeddingConfig::default()).expect("deterministic embedder");
    let line = json!({
        "schema": "engram.retrieval-candidate-eval.v1",
        "candidate_sha": std::env::var("ENGRAM_CANDIDATE_SHA").ok(),
        "features": std::env::var("ENGRAM_CANDIDATE_FEATURES").ok(),
        "corpus_sha256": sha256_hex(&corpus_bytes),
        "corpus_name": corpus.name,
        "corpus_version": corpus.version,
        "deterministic_seed": corpus.deterministic_seed,
        "memory_count": corpus.memories.len(),
        "query_count": corpus.queries.len(),
        "provider": {
            "embedder": embedder.model_name(),
            "dimensions": embedder.dimensions(),
            "network": false,
        },
        "label_provenance": corpus.labeling.as_ref().map(|l| json!({
            "authored_by": l.authored_by,
            "human_review": l.human_review,
            "review_status": l.review_status,
        })),
        "modes": modes,
    });
    println!("ENGRAM_RETRIEVAL_EVAL_JSON={line}");
}
