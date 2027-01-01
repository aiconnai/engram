//! Meilisearch tool handlers (feature-gated behind `meilisearch`).

use serde_json::{json, Value};

use crate::mcp::handlers::HandlerContext;

#[cfg(feature = "meilisearch")]
pub fn meilisearch_search(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::StorageBackend;
    use crate::types::SearchOptions;

    let meili = match &ctx.meili {
        Some(m) => m,
        None => {
            return json!({"error": "Meilisearch not configured. Start server with --meilisearch-url and --meilisearch-indexer."})
        }
    };

    let query = match params.get("query").and_then(|v| v.as_str()) {
        Some(q) => q.to_string(),
        None => return json!({"error": "query is required"}),
    };

    let options = SearchOptions {
        limit: params.get("limit").and_then(|v| v.as_i64()),
        workspace: params
            .get("workspace")
            .and_then(|v| v.as_str())
            .map(String::from),
        tags: params.get("tags").and_then(|v| v.as_array()).map(|arr| {
            arr.iter()
                .filter_map(|t| t.as_str().map(String::from))
                .collect()
        }),
        memory_type: params
            .get("memory_type")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok()),
        ..Default::default()
    };

    match meili.search_memories(&query, options) {
        Ok(results) => {
            let items: Vec<Value> = results
                .iter()
                .map(|r| {
                    json!({
                        "id": r.memory.id,
                        "content": r.memory.content,
                        "memory_type": r.memory.memory_type.as_str(),
                        "tags": r.memory.tags,
                        "workspace": r.memory.workspace,
                        "score": r.score,
                        "created_at": r.memory.created_at.to_rfc3339(),
                    })
                })
                .collect();
            json!({
                "results": items,
                "count": items.len(),
                "backend": "meilisearch"
            })
        }
        Err(e) => json!({"error": e.to_string()}),
    }
}

#[cfg(feature = "meilisearch")]
pub fn meilisearch_reindex(ctx: &HandlerContext, _params: Value) -> Value {
    let indexer = match &ctx.meili_indexer {
        Some(i) => i.clone(),
        None => {
            return json!({"error": "Meilisearch indexer not configured. Start server with --meilisearch-url and --meilisearch-indexer."})
        }
    };

    std::thread::spawn(move || {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => {
                if let Err(e) = rt.block_on(indexer.run_full_sync()) {
                    tracing::error!(
                        error = %crate::observability::redact::redacted(&e),
                        "Meilisearch reindex failed"
                    );
                }
            }
            Err(e) => {
                tracing::error!(
                    error_class = %crate::observability::redact::io_class(&e),
                    "Meilisearch reindex: failed to create runtime"
                );
            }
        }
    });

    json!({
        "status": "reindex_started",
        "message": "Full re-sync from SQLite to Meilisearch started in background."
    })
}

#[cfg(feature = "meilisearch")]
pub fn meilisearch_status(ctx: &HandlerContext, _params: Value) -> Value {
    let meili = match &ctx.meili {
        Some(m) => m,
        None => return json!({"error": "Meilisearch not configured."}),
    };

    let now = chrono::Utc::now().to_rfc3339();
    let sqlite_live_count: Result<i64, _> = ctx.storage.with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM memories
             WHERE valid_to IS NULL AND (expires_at IS NULL OR datetime(expires_at) > datetime(?1))",
            rusqlite::params![now],
            |row| row.get(0),
        )?)
    });

    match meili.get_index_stats() {
        Ok(stats) => {
            let health = match sqlite_live_count {
                Ok(live_count) => meili.health_check_against_sqlite(live_count),
                Err(e) => Err(e),
            };
            json!({
                "configured": true,
                "url": meili.url(),
                "index_stats": stats,
                "healthy": health.as_ref().map(|h| h.healthy).unwrap_or(false),
                "health_error": health
                    .as_ref()
                    .ok()
                    .and_then(|h| h.error.clone())
                    .or_else(|| health.as_ref().err().map(|e| e.to_string())),
                "derived_indexes": health
                    .as_ref()
                    .map(|h| serde_json::to_value(&h.derived_indexes).unwrap_or_else(|_| json!([])))
                    .unwrap_or_else(|_| json!([])),
            })
        }
        Err(e) => json!({"error": e.to_string()}),
    }
}

#[cfg(feature = "meilisearch")]
pub fn meilisearch_config(ctx: &HandlerContext, _params: Value) -> Value {
    match &ctx.meili {
        Some(meili) => json!({
            "configured": true,
            "url": meili.url(),
            "has_api_key": meili.has_api_key(),
            "indexer_enabled": ctx.meili_indexer.is_some(),
            "sync_interval_seconds": ctx.meili_sync_interval,
        }),
        None => json!({
            "configured": false,
            "message": "Meilisearch not configured. Use --meilisearch-url to enable."
        }),
    }
}
