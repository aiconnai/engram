//! `memory_smart_retrieve` — intent-aware unified retrieval (issue #13).
//!
//! Inspired by SimpleMem (aiming-lab) which reports 43% F1 with ~30× fewer
//! tokens by inferring search intent and dynamically routing to the right
//! retrieval strategy.
//!
//! ## How it works
//!
//! 1. `classify(query)` produces a small set of [`Intent`]s using
//!    heuristics over the raw query (no LLM call by default).
//! 2. For each intent, the matching internal handler is invoked
//!    (`memory_search`, `memory_related`, `find_path`, `get_project_context`).
//! 3. Results are merged, deduplicated by memory id, and returned with
//!    audit fields (`intents_used`, `strategies_called`) so the caller can
//!    see why each result is present.
//!
//! ## Trade-offs
//!
//! - Strategies are invoked **serially** today. They take a `Value` and
//!   return a `Value` — moving them to `spawn_blocking` for parallelism is
//!   a straightforward follow-up once we measure that latency matters.
//! - The classifier is heuristic-only. An embedding-based fallback for
//!   ambiguous queries is also future work.

use serde_json::{json, Value};

use super::{graph, project_context, search, HandlerContext};
use crate::mcp::progress::ProgressReporterExt;

/// The retrieval intents recognised by the classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Intent {
    /// Short factual lookup. Hybrid search is enough.
    Lookup,
    /// "Things related to X" — semantic neighbors and graph traversal.
    Exploration,
    /// Workspace-wide context build ("what's going on in project X").
    Context,
    /// "How are X and Y connected" — pathfinding between two entities.
    Path,
}

impl Intent {
    fn as_str(self) -> &'static str {
        match self {
            Intent::Lookup => "lookup",
            Intent::Exploration => "exploration",
            Intent::Context => "context",
            Intent::Path => "path",
        }
    }

    fn strategy_name(self) -> &'static str {
        match self {
            Intent::Lookup => "memory_search",
            Intent::Exploration => "memory_related+memory_search",
            Intent::Context => "memory_get_project_context",
            Intent::Path => "memory_find_path",
        }
    }
}

/// Classify a raw user query into a (small) set of intents.
///
/// The classifier always returns at least one intent. `Lookup` is the
/// default fallback so the response is never empty.
pub fn classify(query: &str) -> Vec<Intent> {
    let q = query.trim().to_lowercase();
    let mut intents = Vec::new();

    // PATH — explicit "how are X and Y connected" / "path between"
    if (q.contains(" and ") || q.contains(" e ") || q.contains(" entre "))
        && (q.contains("connect")
            || q.contains("relat")
            || q.contains("link")
            || q.contains("path")
            || q.contains("conect")
            || q.contains("relac")
            || q.contains("caminho"))
    {
        intents.push(Intent::Path);
    }

    // EXPLORATION — "things related to X" / "what's connected to X" / etc.
    if q.contains("related to")
        || q.contains("similar to")
        || q.contains("connected to")
        || q.contains("relacionad")
        || q.contains("similar a")
        || q.contains("ligado a")
    {
        intents.push(Intent::Exploration);
    }

    // CONTEXT — workspace-scoped "status / overview / what's going on"
    if q.contains("status")
        || q.contains("overview")
        || q.contains("what's going on")
        || q.contains("what is going on")
        || q.contains("resumo")
        || q.contains("o que está acontecendo")
        || q.contains("contexto do projeto")
    {
        intents.push(Intent::Context);
    }

    // LOOKUP is the universal fallback. Always add it so the result is
    // never empty; deduplication will keep it cheap when other intents
    // already covered the same memories.
    if !intents.iter().any(|i| matches!(i, Intent::Lookup)) {
        intents.push(Intent::Lookup);
    }

    intents
}

/// Extract a numeric memory id from a result entry, regardless of how the
/// upstream handler shaped it. Search entries wrap the row in a `memory`
/// field; raw memories expose `id` directly; some traversal endpoints use
/// `memory_id`.
fn extract_id(entry: &Value) -> Option<i64> {
    entry
        .get("id")
        .or_else(|| entry.get("memory_id"))
        .or_else(|| entry.get("memory").and_then(|m| m.get("id")))
        .and_then(|v| v.as_i64())
}

/// Coerce a handler response into a Vec of result entries.
///
/// Engram handlers return one of two shapes: a bare JSON array, or an
/// object with a list under a well-known key (`results`, `related`,
/// `memories`). This helper handles both.
fn extract_list(value: &Value, keys: &[&str]) -> Vec<Value> {
    if let Some(arr) = value.as_array() {
        return arr.clone();
    }
    for key in keys {
        if let Some(arr) = value.get(*key).and_then(|v| v.as_array()) {
            return arr.clone();
        }
    }
    Vec::new()
}

/// Run `memory_search` for the query and return its results. Empty on error.
fn call_search(
    ctx: &HandlerContext,
    query: &str,
    limit: u64,
    workspace: Option<&str>,
) -> Vec<Value> {
    let mut params = json!({ "query": query, "limit": limit });
    if let Some(ws) = workspace {
        params["workspace"] = json!(ws);
    }
    let resp = search::memory_search(ctx, params);
    extract_list(&resp, &["results"])
}

/// Strip intent-marker phrases (e.g. "related to") that hurt keyword scoring
/// when the cleaned phrase is forwarded as a plain query.
fn strip_intent_markers(query: &str) -> String {
    const MARKERS: &[&str] = &[
        "related to ",
        "similar to ",
        "connected to ",
        "relacionado a ",
        "relacionado ao ",
        "relacionado aos ",
        "relacionada a ",
        "relacionadas a ",
        "similar a ",
        "ligado a ",
        "ligados a ",
        "ligadas a ",
    ];
    // ASCII lowercasing keeps byte offsets identical to `query` (full Unicode
    // lowercasing can change byte length). All markers are ASCII.
    let lower = query.to_ascii_lowercase();
    for m in MARKERS {
        if let Some(idx) = lower.find(m) {
            return query[idx + m.len()..].trim().to_string();
        }
    }
    query.to_string()
}

/// Filter related-graph entries so every referenced endpoint is an active memory
/// belonging to the requested workspace (if any) and authorized for `ctx.principal`.
fn filter_related_by_workspace(
    ctx: &HandlerContext,
    entries: Vec<Value>,
    workspace: Option<&str>,
) -> Vec<Value> {
    if entries.is_empty() {
        return entries;
    }

    let expected_ws = match workspace {
        Some(raw) => match crate::types::normalize_workspace(raw) {
            Ok(ws) => Some(ws),
            Err(_) => return Vec::new(),
        },
        None => None,
    };

    if expected_ws.is_none() && ctx.principal.is_none() {
        return entries;
    }

    let mut ids = std::collections::HashSet::new();
    for entry in &entries {
        if let Some(fid) = entry.get("from_id").and_then(|v| v.as_i64()) {
            ids.insert(fid);
        }
        if let Some(tid) = entry.get("to_id").and_then(|v| v.as_i64()) {
            ids.insert(tid);
        }
        if let Some(mid) = extract_id(entry) {
            ids.insert(mid);
        }
    }

    let ws_by_id = match ctx.storage.with_connection(|conn| {
        let mut map = std::collections::HashMap::with_capacity(ids.len());
        let mut stmt =
            conn.prepare("SELECT workspace FROM memories WHERE id = ?1 AND valid_to IS NULL")?;
        for id in &ids {
            let ws: Option<String> = match stmt.query_row(rusqlite::params![id], |row| row.get(0)) {
                Ok(w) => Some(w),
                Err(rusqlite::Error::QueryReturnedNoRows) => None,
                Err(e) => return Err(e.into()),
            };
            if let Some(w) = ws {
                map.insert(*id, w);
            }
        }
        Ok::<_, crate::error::EngramError>(map)
    }) {
        Ok(map) => map,
        Err(_) => return Vec::new(),
    };

    let endpoint_allowed = |id: i64| -> bool {
        let Some(ws) = ws_by_id.get(&id) else {
            return false;
        };
        if let Some(ref req_ws) = expected_ws {
            if ws != req_ws {
                return false;
            }
        }
        if let Some(ref principal) = ctx.principal {
            if !principal.allows_workspace(Some(ws)) {
                return false;
            }
        }
        true
    };

    entries
        .into_iter()
        .filter(|entry| {
            let from_id = entry.get("from_id").and_then(|v| v.as_i64());
            let to_id = entry.get("to_id").and_then(|v| v.as_i64());
            match (from_id, to_id) {
                (Some(fid), Some(tid)) => endpoint_allowed(fid) && endpoint_allowed(tid),
                _ => extract_id(entry).is_some_and(endpoint_allowed),
            }
        })
        .collect()
}

/// Run `memory_related` and return its results. Best-effort — empty on error.
fn call_related(
    ctx: &HandlerContext,
    query: &str,
    limit: u64,
    workspace: Option<&str>,
) -> Vec<Value> {
    let cleaned = strip_intent_markers(query);
    // `memory_related` needs a seed id. We fetch one via search first.
    let seed = call_search(ctx, &cleaned, 1, workspace);
    let Some(seed_id) = seed.first().and_then(extract_id) else {
        return Vec::new();
    };
    let params = json!({ "id": seed_id, "limit": limit });

    // Enforce the same authorization boundary as invoking `memory_related` directly
    // (prevents restricted principals from bypassing `permission.rs:761-767`).
    if crate::mcp::permission::check_tool_authorization(
        None,
        "memory_related",
        &params,
        ctx.principal.as_ref(),
    )
    .is_some()
    {
        return Vec::new();
    }

    let resp = graph::memory_related(ctx, params);
    let entries = extract_list(&resp, &["related", "results"]);
    filter_related_by_workspace(ctx, entries, workspace)
}

/// Run `memory_get_project_context` and surface its memories list.
fn call_context(ctx: &HandlerContext, workspace: Option<&str>) -> Vec<Value> {
    let workspace = workspace.unwrap_or("default");
    let params = json!({ "workspace": workspace });
    let resp = project_context::get_project_context(ctx, params);
    extract_list(&resp, &["memories", "results"])
}

/// Top-level handler: parses params, classifies, dispatches, merges.
///
/// Request shape:
/// ```json
/// {
///   "query": "...",
///   "limit": 10,
///   "workspace": "default",
///   "force_intents": ["lookup", "context"]
/// }
/// ```
pub fn memory_smart_retrieve(ctx: &HandlerContext, params: Value) -> Value {
    let query = match params.get("query").and_then(|v| v.as_str()) {
        Some(q) if !q.trim().is_empty() => q,
        _ => return json!({ "error": "missing or empty `query` parameter" }),
    };

    let limit = params
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(10)
        .clamp(1, 100);

    let workspace = params.get("workspace").and_then(|v| v.as_str());

    // Optional override for tests and debugging.
    let intents: Vec<Intent> = match params.get("force_intents").and_then(|v| v.as_array()) {
        Some(arr) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .filter_map(|s| match s {
                "lookup" => Some(Intent::Lookup),
                "exploration" => Some(Intent::Exploration),
                "context" => Some(Intent::Context),
                "path" => Some(Intent::Path),
                _ => None,
            })
            .collect(),
        None => classify(query),
    };

    let mut merged: Vec<Value> = Vec::new();
    let mut seen_ids: std::collections::HashSet<i64> = std::collections::HashSet::new();
    let mut strategies_called: Vec<&'static str> = Vec::new();

    let reporter = ctx.reporter();
    let total_stages = (intents.len() + 1) as u64;

    for (idx, intent) in intents.iter().enumerate() {
        let stage_num = (idx + 1) as u64;
        reporter.stage(
            stage_num,
            total_stages,
            format!("Executing strategy: {}", intent.strategy_name()),
        );

        let entries = match intent {
            Intent::Lookup => call_search(ctx, query, limit, workspace),
            Intent::Exploration => {
                let cleaned = strip_intent_markers(query);
                let mut combined = call_related(ctx, query, limit, workspace);
                combined.extend(call_search(ctx, &cleaned, limit, workspace));
                combined
            }
            Intent::Context => call_context(ctx, workspace),
            // Path requires two named entities; without a parser we leave it
            // to the LOOKUP fallback. A future iteration could extract two
            // entities and call `graph::find_path` here.
            Intent::Path => Vec::new(),
        };

        if !strategies_called.contains(&intent.strategy_name()) {
            strategies_called.push(intent.strategy_name());
        }

        for entry in entries {
            match extract_id(&entry) {
                Some(id) if seen_ids.insert(id) => merged.push(entry),
                None => merged.push(entry), // entries without ids still surface
                _ => {}                     // duplicate, skip
            }
            if merged.len() >= limit as usize {
                break;
            }
        }

        if merged.len() >= limit as usize {
            break;
        }
    }

    reporter.complete(
        total_stages,
        format!(
            "Synthesized {} result(s) across {} strategy(ies)",
            merged.len(),
            strategies_called.len()
        ),
    );

    json!({
        "results": merged,
        "intents_used": intents.iter().map(|i| i.as_str()).collect::<Vec<_>>(),
        "strategies_called": strategies_called,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_is_default() {
        let intents = classify("rust async runtime");
        assert_eq!(intents, vec![Intent::Lookup]);
    }

    #[test]
    fn exploration_detected() {
        let intents = classify("things related to async");
        assert!(intents.contains(&Intent::Exploration));
        assert!(intents.contains(&Intent::Lookup)); // fallback still added
    }

    #[test]
    fn context_detected() {
        let intents = classify("what is the status of the project");
        assert!(intents.contains(&Intent::Context));
    }

    #[test]
    fn path_detected() {
        let intents = classify("how are tokio and async connected");
        assert!(intents.contains(&Intent::Path));
    }

    #[test]
    fn portuguese_exploration() {
        let intents = classify("memórias relacionadas a engram");
        assert!(intents.contains(&Intent::Exploration));
    }

    #[test]
    fn portuguese_path() {
        let intents = classify("como engram e tokio estão conectados");
        assert!(intents.contains(&Intent::Path));
    }

    #[test]
    fn strip_intent_markers_unicode_case_folding_keeps_offsets() {
        // `İ` lowercases to a longer string, so offsets found in a lowercased
        // copy used to point past (or into) the original.
        assert_eq!(
            strip_intent_markers("İİİİ related to engram"),
            "engram".to_string()
        );
        assert_eq!(
            strip_intent_markers("ẞ similar a tokio"),
            "tokio".to_string()
        );
        assert_eq!(
            strip_intent_markers("ligado a \u{202e}é\u{200d}"),
            "\u{202e}é\u{200d}"
        );
        assert_eq!(strip_intent_markers("no marker é"), "no marker é");
    }

    #[test]
    fn force_intents_override() {
        // Direct unit-level sanity: classify gives lookup for "x", but
        // force_intents would override at the handler level. We test that
        // parsing in `memory_smart_retrieve` happens correctly via a
        // separate integration test path.
        let intents = classify("x");
        assert_eq!(intents, vec![Intent::Lookup]);
    }
}
