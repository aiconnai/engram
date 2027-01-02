//! Opt-in paired-block benchmark mode for the synthetic 10K search corpus.
//!
//! Activated only when `ENGRAM_SEARCH_BENCH_BLOCKS=1` is set on the `search`
//! benchmark binary. Reuses the same 10K 64-d corpus setup as `benches/search.rs`
//! and serves line-delimited timing commands over stdin/stdout without writing
//! logs to stdout.

use std::error::Error;
use std::io::{self, BufRead, Write};

use super::*;

const CORPUS_SIZE: usize = 10_000;
const EMBEDDING_DIMS: usize = 64;
const QUERY: &str = "authentication JWT tokens";
const WARMUP_CYCLES: usize = 50;
const TIMED_ITERATIONS: usize = 11;
const WARMUP_OPS: [&str; 3] = ["keyword", "semantic", "hybrid"];

pub(super) fn run() -> Result<(), Box<dyn Error>> {
    let storage = setup_storage_with_embeddings(CORPUS_SIZE, EMBEDDING_DIMS);
    let embedding = TfIdfEmbedder::new(EMBEDDING_DIMS).embed(QUERY)?;
    let config = SearchConfig::default();
    assert_eq!(
        engram::search::select_search_strategy(QUERY),
        SearchStrategy::Hybrid
    );

    let search = |op: &str| -> Result<(), Box<dyn Error>> {
        let (strategy, limit, min_score) = match op {
            "hybrid" => (None, 10, None),
            "keyword" => (Some(SearchStrategy::KeywordOnly), 10, None),
            "semantic" => (Some(SearchStrategy::SemanticOnly), 20, Some(0.0)),
            _ => return Err(format!("unknown benchmark command: {op:?}").into()),
        };
        let options = SearchOptions {
            strategy,
            limit: Some(limit),
            min_score,
            ..Default::default()
        };
        let hits = storage.with_connection(|conn| {
            hybrid_search(
                conn,
                black_box(QUERY),
                Some(embedding.as_slice()),
                &options,
                &config,
            )
        })?;
        assert_eq!(black_box(hits).len(), limit as usize, "{op} hit count");
        Ok(())
    };

    for _ in 0..WARMUP_CYCLES {
        for op in WARMUP_OPS {
            search(op)?;
        }
    }

    let mut stdout = io::stdout().lock();
    writeln!(stdout, "ready")?;
    stdout.flush()?;
    for line in io::stdin().lock().lines() {
        let op = line?;
        search(&op)?;
        let start = Instant::now();
        for _ in 0..TIMED_ITERATIONS {
            search(&op)?;
        }
        writeln!(stdout, "{}", start.elapsed().as_nanos())?;
        stdout.flush()?;
    }
    Ok(())
}
