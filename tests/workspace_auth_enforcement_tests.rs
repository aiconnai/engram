//! Integration tests for Central Workspace & Scoped Auth Enforcement (RFC 0006 — Tier 1).

use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde_json::json;

use engram::auth::{PermissionSet, TokenClaims, TransportPrincipal, UserId};
use engram::embedding::{create_embedder, EmbeddingCache};
use engram::mcp::error::ToolError;
use engram::mcp::handlers::{dispatch, HandlerContext};
use engram::mcp::permission::check_tool_authorization;
use engram::search::{AdaptiveCacheConfig, FuzzyEngine, SearchConfig, SearchResultCache};
use engram::storage::scope_grants::grant_scope_access;
use engram::storage::Storage;
use engram::types::EmbeddingConfig;

fn test_ctx() -> HandlerContext {
    let storage = Storage::open_in_memory().expect("in-memory storage");
    let embedder = create_embedder(&EmbeddingConfig::default()).expect("tfidf embedder");
    HandlerContext {
        storage,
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

fn create_principal(
    user_id: &str,
    namespace: Option<&str>,
    permissions: PermissionSet,
) -> TransportPrincipal {
    TransportPrincipal::from_token_claims(TokenClaims {
        user_id: UserId::from_string(user_id),
        key_id: format!("key-{user_id}"),
        permissions,
        namespace: namespace.map(str::to_string),
        issued_at: Utc::now(),
        expires_at: None,
    })
    .expect("valid token claims")
}

#[test]
fn test_principal_workspace_namespace_isolation() {
    let principal = create_principal(
        "agent-finance",
        Some("finance_workspace"),
        PermissionSet::standard_user(),
    );

    // 1. Permitted own workspace
    let res_ok = check_tool_authorization(
        None,
        "memory_create",
        &json!({"content": "Q3 balance report", "workspace": "finance_workspace"}),
        Some(&principal),
    );
    assert!(res_ok.is_none(), "should permit own workspace access");

    // 2. Denied foreign workspace
    let res_denied = check_tool_authorization(
        None,
        "memory_create",
        &json!({"content": "Access foreign data", "workspace": "engineering_workspace"}),
        Some(&principal),
    );
    assert!(res_denied.is_some(), "should deny foreign workspace access");
    let denial = res_denied.unwrap();
    assert!(ToolError::is_error_response(&denial));
    assert_eq!(denial["error"]["code"], "permission_denied");

    // 3. Denied global query when namespace restricted
    let res_global = check_tool_authorization(
        None,
        "memory_search",
        &json!({"query": "cross workspace search", "global": true}),
        Some(&principal),
    );
    assert!(
        res_global.is_some(),
        "should deny global search across namespaces"
    );
}

#[test]
fn test_principal_permission_mode_enforcement() {
    let read_only_principal = create_principal("agent-readonly", None, PermissionSet::read_only());

    // 1. Read tool allowed
    let read_check = check_tool_authorization(
        None,
        "memory_search",
        &json!({"query": "hello"}),
        Some(&read_only_principal),
    );
    assert!(read_check.is_none(), "read-only principal can search");

    // 2. Write tool denied
    let write_check = check_tool_authorization(
        None,
        "memory_create",
        &json!({"content": "attempt write"}),
        Some(&read_only_principal),
    );
    assert!(
        write_check.is_some(),
        "read-only principal cannot create memories"
    );
    let denial = write_check.unwrap();
    assert_eq!(denial["error"]["code"], "permission_denied");
    assert_eq!(denial["error"]["current_mode"], "read_only");
    assert_eq!(denial["error"]["required_mode"], "scoped_write");

    // 3. Admin tool denied
    let admin_check = check_tool_authorization(
        None,
        "memory_delete",
        &json!({"id": 123}),
        Some(&read_only_principal),
    );
    assert!(admin_check.is_some(), "read-only principal cannot delete");
    assert_eq!(admin_check.unwrap()["error"]["required_mode"], "admin");
}

#[test]
fn test_hierarchical_scope_grant_enforcement_in_dispatch() {
    let ctx = test_ctx();
    let scope_target = "global/org:acme/project:engram";

    // Setup initial scope grant for agent-1 (read-only on ancestor "global/org:acme")
    ctx.storage
        .with_connection(|conn| {
            grant_scope_access(conn, "agent-1", "global/org:acme", "read", Some("admin"))?;
            Ok(())
        })
        .expect("grant setup");

    // 1. Read check inherits ancestor permission and succeeds
    ctx.storage
        .with_connection(|conn| {
            let res = check_tool_authorization(
                Some(conn),
                "memory_search",
                &json!({
                    "query": "architecture",
                    "agent_id": "agent-1",
                    "scope_path": scope_target
                }),
                None,
            );
            assert!(
                res.is_none(),
                "ancestor read grant permits child scope read"
            );
            Ok(())
        })
        .unwrap();

    // 2. Write check fails because agent-1 only has read permission
    ctx.storage
        .with_connection(|conn| {
            let res = check_tool_authorization(
                Some(conn),
                "memory_create",
                &json!({
                    "content": "new memory",
                    "agent_id": "agent-1",
                    "scope_path": scope_target
                }),
                None,
            );
            assert!(res.is_some(), "read-only grant should deny write operation");
            let denial = res.unwrap();
            assert_eq!(denial["error"]["code"], "permission_denied");
            assert_eq!(denial["error"]["details"]["required_permission"], "write");
            assert_eq!(denial["error"]["details"]["agent_id"], "agent-1");
            assert_eq!(denial["error"]["details"]["scope"], scope_target);
            Ok(())
        })
        .unwrap();

    // 3. Upgrade grant to write and verify dispatch succeeds
    ctx.storage
        .with_connection(|conn| {
            grant_scope_access(conn, "agent-1", scope_target, "write", Some("admin"))?;
            Ok(())
        })
        .expect("upgrade grant");

    let create_result = dispatch(
        &ctx,
        "memory_create",
        json!({
            "content": "Scoped memory content",
            "agent_id": "agent-1",
            "scope_path": scope_target
        }),
    );
    assert!(
        create_result.get("error").is_none(),
        "dispatch should permit memory creation after write grant: {create_result}"
    );
    assert!(create_result.get("id").is_some());

    // 4. Unauthorized agent-2 fails through dispatch
    let unauth_result = dispatch(
        &ctx,
        "memory_create",
        json!({
            "content": "Unauthorized attempt",
            "agent_id": "agent-2",
            "scope_path": scope_target
        }),
    );
    assert!(ToolError::is_error_response(&unauth_result));
    assert_eq!(unauth_result["error"]["code"], "permission_denied");
    assert_eq!(unauth_result["error"]["details"]["agent_id"], "agent-2");
}

#[test]
fn test_dispatch_enforces_transport_principal() {
    let mut ctx = test_ctx();
    let principal = create_principal(
        "agent-scoped",
        Some("tenant-a"),
        PermissionSet::standard_user(),
    );
    ctx.principal = Some(principal);

    // 1. Dispatch to allowed workspace succeeds
    let ok_res = dispatch(
        &ctx,
        "memory_create",
        json!({
            "content": "Allowed tenant data",
            "workspace": "tenant-a"
        }),
    );
    assert!(
        ok_res.get("error").is_none(),
        "dispatch must allow operation within principal workspace: {ok_res}"
    );
    assert!(ok_res.get("id").is_some());

    // 2. Dispatch to foreign workspace is rejected by central authorization in dispatch()
    let denied_res = dispatch(
        &ctx,
        "memory_create",
        json!({
            "content": "Cross-tenant intrusion attempt",
            "workspace": "tenant-b"
        }),
    );
    assert!(
        ToolError::is_error_response(&denied_res),
        "dispatch must reject operation in foreign workspace"
    );
    assert_eq!(denied_res["error"]["code"], "permission_denied");
}

// ── C1: persisted-workspace authorization on the real dispatch path ─────────
//
// These tests drive `dispatch` (the function every transport ends in) with a
// transport principal attached, and also call the handlers directly to prove
// the in-transaction check does not depend on the dispatcher guard. Every
// negative case asserts: structured error, no content leak, foreign and
// nonexistent IDs indistinguishable, and no side effects on the target row.

const OWN_WS: &str = "tenant-a";
const FOREIGN_WS: &str = "tenant-b";
const FOREIGN_SECRET: &str = "zebracorn foreign payroll secret";
const OWN_CONTENT: &str = "zebracorn own roadmap note";

fn seed_memory(ctx: &HandlerContext, content: &str, workspace: &str) -> i64 {
    let created = dispatch(
        ctx,
        "memory_create",
        json!({"content": content, "workspace": workspace, "importance": 0.9}),
    );
    created["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("seed memory_create failed: {created}"))
}

/// Full persisted state of one memory row plus rows that reference it.
fn row_state(ctx: &HandlerContext, id: i64) -> String {
    ctx.storage
        .with_connection(|conn| {
            let row: Vec<rusqlite::types::Value> = conn
                .query_row(
                    "SELECT content, workspace, access_count, last_accessed_at, updated_at,
                            stability, version, importance, valid_to, lifecycle_state, tier
                     FROM memories WHERE id = ?1",
                    [id],
                    |r| (0..11).map(|i| r.get(i)).collect(),
                )
                .unwrap_or_default();
            let reinforcements: i64 = conn.query_row(
                "SELECT COUNT(*) FROM memory_reinforcements WHERE memory_id = ?1",
                [id],
                |r| r.get(0),
            )?;
            let crossrefs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM crossrefs
                 WHERE (from_id = ?1 OR to_id = ?1) AND valid_to IS NULL",
                [id],
                |r| r.get(0),
            )?;
            Ok(format!(
                "{row:?} reinforcements={reinforcements} crossrefs={crossrefs}"
            ))
        })
        .expect("read row state")
}

#[test]
fn read_only_memory_getters_leave_access_and_reinforcement_unchanged() {
    let mut ctx = test_ctx();
    let id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let before = row_state(&ctx, id);

    for tool in ["memory_get", "memory_get_public", "memory_get_full"] {
        for key in ["_permission_mode", "permission_mode"] {
            let mut args = json!({"id": id, "workspace": OWN_WS});
            args[key] = json!("read_only");
            let result = dispatch(&ctx, tool, args);
            assert_eq!(result["content"], OWN_CONTENT, "{key}: {result}");
            assert_eq!(row_state(&ctx, id), before, "{tool}: {key}");
        }
    }
    let explained = dispatch(
        &ctx,
        "memory_search",
        json!({
            "query": OWN_CONTENT,
            "workspace": OWN_WS,
            "explain": true,
            "_permission_mode": "read_only"
        }),
    );
    assert!(
        explained["results"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["memory"]["id"] == id)),
        "{explained}"
    );
    assert_eq!(row_state(&ctx, id), before, "explained search");

    ctx.principal = Some(create_principal(
        "reader",
        Some(OWN_WS),
        PermissionSet::read_only(),
    ));
    for tool in ["memory_get", "memory_get_public"] {
        let result = dispatch(&ctx, tool, json!({"id": id, "workspace": OWN_WS}));
        assert_eq!(result["content"], OWN_CONTENT, "{result}");
        assert_eq!(row_state(&ctx, id), before, "{tool}: read-only token");
    }
}

#[test]
fn observational_reads_respect_the_write_ceiling() {
    let mut ctx = test_ctx();
    let id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let linked = seed_memory(&ctx, "linked sprint planning note", OWN_WS);
    let link = dispatch(
        &ctx,
        "memory_link",
        json!({"from_id": id, "to_id": linked, "edge_type": "related_to"}),
    );
    assert!(!ToolError::is_error_response(&link), "{link}");

    let total_changes = || {
        ctx.storage
            .with_connection(|conn| {
                Ok(conn.query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0))?)
            })
            .unwrap()
    };
    let before = total_changes();
    let mut writers = Vec::new();
    let calls = [
        ("memory_stats", json!({}), "total_memories"),
        ("memory_soft_trim", json!({"id": id}), "trimmed_content"),
        ("memory_content_stats", json!({"id": id}), "stats"),
        ("drawer_open", json!({"id": id}), "content"),
        ("memory_compress", json!({"id": id}), "compressed_tokens"),
        ("memory_decompress", json!({"id": id}), "content"),
        (
            "memory_compress_for_context",
            json!({"ids": [id, linked]}),
            "entries",
        ),
        (
            "memory_compress_aaak",
            json!({"memory_id": id}),
            "compressed",
        ),
        (
            "memory_get_archived_output",
            json!({"archive_id": id}),
            "content",
        ),
        (
            "memory_build_context",
            json!({"query": "zebracorn", "workspace": OWN_WS, "depth": 2}),
            "prompt",
        ),
    ];
    for (tool, mut args, response_key) in calls {
        args["_permission_mode"] = json!("read_only");
        let before_call = total_changes();
        let result = dispatch(&ctx, tool, args);
        assert!(result.get(response_key).is_some(), "{tool}: {result}");
        if tool == "memory_build_context" {
            assert_eq!(result["memories_used"], 2, "{result}");
        }
        if total_changes() != before_call {
            writers.push(tool);
        }
    }
    assert!(
        writers.is_empty(),
        "observational calls wrote rows: {writers:?}"
    );
    assert_eq!(total_changes(), before);

    let before = row_state(&ctx, id);
    ctx.principal = Some(create_principal("reader", None, PermissionSet::read_only()));
    let args = json!({"id": id, "permission_mode": "scoped_write"});
    let result = dispatch(&ctx, "drawer_open", args.clone());
    assert_eq!(result["content"], OWN_CONTENT, "{result}");
    assert_eq!(row_state(&ctx, id), before, "read-only credential");

    ctx.principal = Some(create_principal(
        "writer",
        None,
        PermissionSet::standard_user(),
    ));
    let result = dispatch(&ctx, "drawer_open", args.clone());
    assert_eq!(result["content"], OWN_CONTENT, "{result}");
    let tracked = engram::storage::queries::get_memory_readonly;
    let memory = ctx
        .storage
        .with_connection(|conn| tracked(conn, id))
        .unwrap();
    assert_eq!(memory.access_count, 1);
    assert!(memory.last_accessed_at.is_some());

    let result = dispatch(&ctx, "memory_get", args);
    assert_eq!(result["content"], OWN_CONTENT, "{result}");
    let reinforced = ctx
        .storage
        .with_connection(|conn| tracked(conn, id))
        .unwrap();
    assert_eq!(reinforced.access_count, 2);
    assert!(reinforced.stability > memory.stability);
}

#[test]
fn palace_visualization_export_requires_write_permission() {
    use engram::mcp::permission::{required_mode_for_call, PermissionMode};

    // Exercise both filesystem policies without changing the environment of
    // concurrent tests. Each child writes exclusively inside the test directory.
    const CHILD: &str = "ENGRAM_TEST_PALACE_EXPORT_DIR";
    let Some(test_dir) = std::env::var_os(CHILD) else {
        let dir = tempfile::tempdir().unwrap();
        for confined in [false, true] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "palace_visualization_export_requires_write_permission",
                ])
                .env(CHILD, dir.path())
                .env_remove("ENGRAM_EXPORT_BASE_DIR");
            if confined {
                child.env("ENGRAM_EXPORT_BASE_DIR", dir.path());
            }
            assert!(child.status().unwrap().success(), "confined={confined}");
        }
        return;
    };
    let ctx = test_ctx();
    let confined = std::env::var_os("ENGRAM_EXPORT_BASE_DIR").is_some();
    let path = std::path::PathBuf::from(test_dir).join(if confined {
        "confined.txt"
    } else {
        "unconfined.txt"
    });
    let render = json!({"workspace": OWN_WS, "format": "ascii", "_permission_mode": "read_only"});
    let mut export = render.clone();
    export["output_path"] = json!(path);

    assert_eq!(
        required_mode_for_call("palace_visualize", &render),
        PermissionMode::ReadOnly
    );
    assert_eq!(
        required_mode_for_call("palace_visualize", &export),
        if confined {
            PermissionMode::ScopedWrite
        } else {
            PermissionMode::Maintenance
        }
    );
    let rendered = dispatch(&ctx, "palace_visualize", render);
    assert!(rendered["rendered"].is_string(), "{rendered}");
    let denied = dispatch(&ctx, "palace_visualize", export.clone());
    assert_eq!(denied["error"]["code"], "permission_denied", "{denied}");
    assert!(!path.exists());

    export["_permission_mode"] = json!("scoped_write");
    if !confined {
        let denied = dispatch(&ctx, "palace_visualize", export.clone());
        assert_eq!(denied["error"]["code"], "permission_denied", "{denied}");
        assert!(!path.exists());
        export["_permission_mode"] = json!("maintenance");
    }
    let written = dispatch(&ctx, "palace_visualize", export);
    assert_eq!(written["rendered"], rendered["rendered"], "{written}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        rendered["rendered"]
    );
}

fn memory_count(ctx: &HandlerContext) -> i64 {
    ctx.storage
        .with_connection(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?)
        })
        .expect("memory count")
}

fn nonexistent_id(ctx: &HandlerContext) -> i64 {
    ctx.storage
        .with_connection(|conn| {
            let max: i64 =
                conn.query_row("SELECT COALESCE(MAX(id), 0) FROM memories", [], |r| {
                    r.get(0)
                })?;
            Ok(max + 10_000)
        })
        .expect("max id")
}

/// Replace the caller-supplied id so foreign and nonexistent denials compare.
fn normalized(response: &serde_json::Value, id: i64) -> String {
    // Replace only whole-token occurrences of the caller-supplied id.
    let id = id.to_string();
    response
        .to_string()
        .replace(&format!("'{id}'"), "'<ID>'")
        .replace(&format!("\\\"{id}\\\""), "\\\"<ID>\\\"")
        .replace(&format!("\"{id}\""), "\"<ID>\"")
        .replace(&format!(": {id}\""), ": <ID>\"")
        .replace(&format!(": {id}\\\""), ": <ID>\\\"")
}

fn dispatch_as(
    ctx: &mut HandlerContext,
    principal: &TransportPrincipal,
    tool: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    ctx.principal = Some(principal.clone());
    let response = dispatch(ctx, tool, params);
    ctx.principal = None;
    response
}

fn assert_not_found_without_leak(response: &serde_json::Value, context: &str) {
    assert!(
        ToolError::is_error_response(response),
        "{context}: expected structured error, got {response}"
    );
    assert_eq!(
        response["error"]["code"], "not_found",
        "{context}: foreign IDs must be indistinguishable from missing ones: {response}"
    );
    assert!(
        !response.to_string().contains("payroll"),
        "{context}: foreign content leaked: {response}"
    );
}

#[test]
fn test_claimed_workspace_does_not_authorize_foreign_id() {
    let mut ctx = test_ctx();
    let own_id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let foreign_id = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);
    let default_id = seed_memory(&ctx, "zebracorn default public note", "default");
    let foreign_default_id = seed_memory(&ctx, FOREIGN_SECRET, "private");
    let missing_id = nonexistent_id(&ctx);

    let authenticated = create_principal("agent-a", Some(OWN_WS), PermissionSet::standard_user());
    let anonymous = TransportPrincipal::anonymous_loopback();

    // (principal, claimed workspace, own id, foreign id)
    let cases = [
        ("authenticated", &authenticated, OWN_WS, own_id, foreign_id),
        (
            "anonymous_loopback",
            &anonymous,
            "default",
            default_id,
            foreign_default_id,
        ),
    ];

    for (label, principal, claimed, legit_id, target_id) in cases {
        for tool in ["memory_get", "memory_get_public"] {
            let context = format!("{label}/{tool}");
            let before = row_state(&ctx, target_id);

            let foreign = dispatch_as(
                &mut ctx,
                principal,
                tool,
                json!({"id": target_id, "workspace": claimed}),
            );
            assert_not_found_without_leak(&foreign, &context);
            assert_eq!(
                before,
                row_state(&ctx, target_id),
                "{context}: denied read must not reinforce or touch access tracking"
            );

            let missing = dispatch_as(
                &mut ctx,
                principal,
                tool,
                json!({"id": missing_id, "workspace": claimed}),
            );
            assert_eq!(
                normalized(&foreign, target_id),
                normalized(&missing, missing_id),
                "{context}: foreign and nonexistent IDs must be indistinguishable"
            );

            let legit = dispatch_as(
                &mut ctx,
                principal,
                tool,
                json!({"id": legit_id, "workspace": claimed}),
            );
            assert!(
                !ToolError::is_error_response(&legit),
                "{context}: legitimate ID in own workspace must be readable: {legit}"
            );
            assert_eq!(legit["id"], legit_id, "{context}: wrong memory returned");
        }

        // Version history is another by-ID read of the same row.
        let versions = dispatch_as(
            &mut ctx,
            principal,
            "memory_versions",
            json!({"id": target_id, "workspace": claimed}),
        );
        assert_not_found_without_leak(&versions, &format!("{label}/memory_versions"));
    }
}

#[test]
fn test_foreign_id_mutations_denied_without_side_effects() {
    let mut ctx = test_ctx();
    let own_id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let foreign_id = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);
    let foreign_peer = seed_memory(&ctx, "zebracorn foreign peer", FOREIGN_WS);
    let linked = dispatch(
        &ctx,
        "memory_link",
        json!({"from_id": foreign_id, "to_id": foreign_peer, "edge_type": "related_to"}),
    );
    assert!(
        !ToolError::is_error_response(&linked),
        "seed link: {linked}"
    );

    // Namespaced admin: every permission mode allows the tool, so only the
    // workspace check can stop the call.
    let writer = create_principal("agent-a", Some(OWN_WS), PermissionSet::admin());

    let attempts = [
        (
            "memory_update",
            json!({"id": foreign_id, "workspace": OWN_WS, "content": "overwritten"}),
        ),
        (
            "memory_delete",
            json!({"id": foreign_id, "workspace": OWN_WS}),
        ),
        (
            "memory_delete_batch",
            json!({"ids": [own_id, foreign_id], "workspace": OWN_WS}),
        ),
        (
            "memory_link",
            json!({"from_id": own_id, "to_id": foreign_id, "workspace": OWN_WS}),
        ),
        (
            "memory_unlink",
            json!({"from_id": foreign_id, "to_id": foreign_peer, "workspace": OWN_WS}),
        ),
        (
            "workspace_move",
            json!({"id": foreign_id, "workspace": OWN_WS}),
        ),
        // Creation tools that reference another memory by ID.
        (
            "memory_create",
            json!({"content": "summary", "workspace": OWN_WS, "summary_of_id": foreign_id}),
        ),
        (
            "memory_create_section",
            json!({"title": "s", "content": "c", "workspace": OWN_WS, "parent_id": foreign_id}),
        ),
    ];

    for (tool, params) in attempts {
        let own_before = row_state(&ctx, own_id);
        let foreign_before = row_state(&ctx, foreign_id);
        let peer_before = row_state(&ctx, foreign_peer);
        let count_before = memory_count(&ctx);

        let response = dispatch_as(&mut ctx, &writer, tool, params);
        assert_eq!(
            count_before,
            memory_count(&ctx),
            "{tool}: row created or removed"
        );

        assert_not_found_without_leak(&response, tool);
        assert_eq!(
            foreign_before,
            row_state(&ctx, foreign_id),
            "{tool}: foreign row changed"
        );
        assert_eq!(
            peer_before,
            row_state(&ctx, foreign_peer),
            "{tool}: foreign peer changed"
        );
        assert_eq!(
            own_before,
            row_state(&ctx, own_id),
            "{tool}: partial mutation of own row"
        );
    }

    // Positive control: the same principal can mutate its own memory.
    let updated = dispatch_as(
        &mut ctx,
        &writer,
        "memory_update",
        json!({"id": own_id, "workspace": OWN_WS, "content": "own update"}),
    );
    assert_eq!(
        updated["content"], "own update",
        "own update failed: {updated}"
    );
}

#[test]
fn test_handler_checks_workspace_inside_mutation_transaction() {
    use engram::mcp::handlers::memory_crud;

    let mut ctx = test_ctx();
    let own_root = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let foreign_id = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);
    // An unrestricted caller chained a foreign memory under the own root.
    let chained = dispatch(
        &ctx,
        "memory_link",
        json!({"from_id": own_root, "to_id": foreign_id, "edge_type": "supersedes"}),
    );
    assert!(
        !ToolError::is_error_response(&chained),
        "seed chain: {chained}"
    );

    let writer = create_principal("agent-a", Some(OWN_WS), PermissionSet::admin());

    // Through dispatch: the root passes the pre-dispatch guard, but the chain
    // member is foreign, so the whole transaction must roll back.
    let own_before = row_state(&ctx, own_root);
    let foreign_before = row_state(&ctx, foreign_id);
    let cascade = dispatch_as(
        &mut ctx,
        &writer,
        "memory_delete",
        json!({"id": own_root, "workspace": OWN_WS, "cascade_chain": true}),
    );
    assert_not_found_without_leak(&cascade, "memory_delete cascade_chain");
    assert_eq!(
        own_before,
        row_state(&ctx, own_root),
        "cascade partially deleted root"
    );
    assert_eq!(
        foreign_before,
        row_state(&ctx, foreign_id),
        "cascade deleted foreign"
    );

    // Direct handler calls bypass the dispatcher guard entirely: the handler's
    // own transaction must still refuse the foreign row.
    ctx.principal = Some(writer);
    let direct = [
        memory_crud::memory_update(&ctx, json!({"id": foreign_id, "content": "overwritten"})),
        memory_crud::memory_delete(&ctx, json!({"id": foreign_id})),
        memory_crud::memory_delete_batch(&ctx, json!({"ids": [foreign_id]})),
        memory_crud::memory_get(&ctx, json!({"id": foreign_id})),
        memory_crud::memory_get_public(&ctx, json!({"id": foreign_id})),
    ];
    for response in &direct {
        assert_not_found_without_leak(response, "direct handler call");
    }
    // Handlers with the legacy `{"error": "<text>"}` shape still refuse the row.
    for response in [
        engram::mcp::handlers::graph::memory_link(
            &ctx,
            json!({"from_id": own_root, "to_id": foreign_id}),
        ),
        engram::mcp::handlers::graph::memory_unlink(
            &ctx,
            json!({"from_id": own_root, "to_id": foreign_id, "edge_type": "supersedes"}),
        ),
        engram::mcp::handlers::workspace::workspace_move(
            &ctx,
            json!({"id": foreign_id, "workspace": OWN_WS}),
        ),
    ] {
        let text = response["error"].as_str().unwrap_or_default();
        assert!(text.contains("not found"), "legacy handler: {response}");
        assert!(
            !response.to_string().contains("payroll"),
            "leak: {response}"
        );
    }
    assert_eq!(
        foreign_before,
        row_state(&ctx, foreign_id),
        "direct handler mutated"
    );
}

#[test]
fn test_restricted_principal_cannot_scope_unscoped_tool_with_claim() {
    let mut ctx = test_ctx();
    let own_id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let _foreign = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);
    let reader = create_principal("agent-a", Some(OWN_WS), PermissionSet::read_only());

    // These tools ignore a `workspace` argument (no such parameter in their
    // schema), so the claim cannot scope them: conservative denial.
    for (tool, params) in [
        (
            "memory_export_graph",
            json!({"format": "json", "workspace": OWN_WS}),
        ),
        (
            "memory_export_graph",
            json!({"format": "json", "focus_id": own_id, "workspace": OWN_WS}),
        ),
        ("memory_related", json!({"id": own_id, "workspace": OWN_WS})),
        (
            "memory_get_full",
            json!({"id": own_id, "workspace": OWN_WS}),
        ),
    ] {
        let response = dispatch_as(&mut ctx, &reader, tool, params);
        assert!(
            ToolError::is_error_response(&response),
            "{tool}: expected denial, got {response}"
        );
        assert_eq!(
            response["error"]["code"], "permission_denied",
            "{tool}: {response}"
        );
        assert!(
            !response.to_string().contains("payroll"),
            "{tool}: foreign content leaked: {response}"
        );
    }
}

#[test]
fn test_listing_and_search_stay_in_claimed_workspace() {
    let mut ctx = test_ctx();
    let own_id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let _foreign = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);
    let reader = create_principal("agent-a", Some(OWN_WS), PermissionSet::read_only());

    let listed = dispatch_as(
        &mut ctx,
        &reader,
        "memory_list",
        json!({"workspace": OWN_WS}),
    );
    assert!(
        !ToolError::is_error_response(&listed),
        "memory_list: {listed}"
    );
    assert!(
        listed.to_string().contains(OWN_CONTENT),
        "own row missing: {listed}"
    );
    assert!(
        !listed.to_string().contains("payroll"),
        "list leaked: {listed}"
    );

    let searched = dispatch_as(
        &mut ctx,
        &reader,
        "memory_search",
        json!({"query": "zebracorn", "workspace": OWN_WS}),
    );
    assert!(
        !ToolError::is_error_response(&searched),
        "memory_search: {searched}"
    );
    assert!(
        !searched.to_string().contains("payroll"),
        "search leaked: {searched}"
    );

    // A foreign workspace claim is denied before any listing happens.
    for tool in ["memory_list", "memory_search"] {
        let denied = dispatch_as(
            &mut ctx,
            &reader,
            tool,
            json!({"query": "zebracorn", "workspace": FOREIGN_WS}),
        );
        assert_eq!(
            denied["error"]["code"], "permission_denied",
            "{tool}: {denied}"
        );
    }
    let _ = own_id;
}

#[test]
fn test_case_variant_workspace_keys_do_not_widen_scope() {
    let mut ctx = test_ctx();
    let _own = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let _foreign = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);
    let reader = create_principal("agent-a", Some(OWN_WS), PermissionSet::read_only());

    // Only the lowercase key is a workspace claim; a case variant alone is no
    // claim at all, so a namespaced principal is denied conservatively.
    for key in ["Workspace", "WORKSPACE"] {
        let mut params = serde_json::Map::new();
        params.insert(key.to_string(), json!(FOREIGN_WS));
        let response = dispatch_as(
            &mut ctx,
            &reader,
            "memory_list",
            serde_json::Value::Object(params),
        );
        assert_eq!(
            response["error"]["code"], "permission_denied",
            "{key}: {response}"
        );
    }

    // Mixed keys: the handler honors only `workspace`, which is the own one.
    let mixed = dispatch_as(
        &mut ctx,
        &reader,
        "memory_list",
        json!({"workspace": OWN_WS, "WORKSPACE": FOREIGN_WS, "Workspace": FOREIGN_WS}),
    );
    assert!(!ToolError::is_error_response(&mixed), "mixed keys: {mixed}");
    assert!(
        !mixed.to_string().contains("payroll"),
        "mixed keys leaked: {mixed}"
    );
}

#[test]
fn test_unrestricted_and_missing_principal_contracts() {
    let mut ctx = test_ctx();
    let foreign_id = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);

    // stdio contract: no transport principal means the local process owner.
    let stdio = dispatch(&ctx, "memory_get", json!({"id": foreign_id}));
    assert_eq!(stdio["id"], foreign_id, "stdio owner read failed: {stdio}");

    // A principal without a namespace (process bearer / unscoped token) is
    // authorized for every workspace.
    let unscoped = create_principal("operator", None, PermissionSet::standard_user());
    let read = dispatch_as(&mut ctx, &unscoped, "memory_get", json!({"id": foreign_id}));
    assert_eq!(read["id"], foreign_id, "unscoped read failed: {read}");
}

// ── C1 review round 1 ────────────────────────────────────────────────────────

/// `context_*` tools declare `workspace` as an alias for `workspace_path_hash`
/// (a caller-asserted scope compared by the artifact policy), not the memory
/// workspace. A restricted principal's claim cannot bind them, so they are
/// refused before any lookup (no existence oracle on artifact IDs).
#[test]
fn test_workspace_alias_context_tools_denied_for_restricted_principal() {
    let mut ctx = test_ctx();
    let writer = create_principal("agent-a", Some(OWN_WS), PermissionSet::standard_user());
    let anonymous = TransportPrincipal::anonymous_loopback();

    let calls = [
        (
            "context_get_artifact",
            json!({"artifact_id": "artifact-x", "reason": "audit", "workspace_path_hash": "other-hash"}),
        ),
        (
            "context_search",
            json!({"query": "deploy", "workspace_path_hash": "other-hash"}),
        ),
        (
            "context_build_bundle",
            json!({"workspace_path_hash": "other-hash"}),
        ),
        (
            "context_record",
            json!({"kind": "note", "workspace_path_hash": "other-hash"}),
        ),
        (
            "context_record_artifact",
            json!({"kind": "log", "content": "x", "workspace_path_hash": "other-hash"}),
        ),
    ];

    for (label, principal, claim) in [
        ("namespaced", &writer, OWN_WS),
        ("anonymous", &anonymous, "default"),
    ] {
        for (tool, base) in &calls {
            let mut params = base.clone();
            params["workspace"] = json!(claim);
            let response = dispatch_as(&mut ctx, principal, tool, params);
            assert_eq!(
                response["error"]["code"], "permission_denied",
                "{label}/{tool}: {response}"
            );
            if label == "namespaced" || !tool.starts_with("context_record") {
                assert_eq!(
                    response["error"]["details"]["reason"], "tool_not_workspace_scoped",
                    "{label}/{tool}: {response}"
                );
            }
        }
    }
}

/// Positive controls: the guards never block a restricted principal acting on
/// its own rows.
#[test]
fn test_restricted_principal_own_id_positive_controls() {
    let mut ctx = test_ctx();
    let writer = create_principal("agent-a", Some(OWN_WS), PermissionSet::admin());
    let a = seed_memory(&ctx, "own a", OWN_WS);
    let b = seed_memory(&ctx, "own b", OWN_WS);
    let c = seed_memory(&ctx, "own c", OWN_WS);
    let root = seed_memory(&ctx, "own chain root", OWN_WS);
    let member = seed_memory(&ctx, "own chain member", OWN_WS);
    let ok = |response: &serde_json::Value, what: &str| {
        assert!(
            !ToolError::is_error_response(response),
            "{what}: {response}"
        );
    };

    let moved = dispatch_as(
        &mut ctx,
        &writer,
        "workspace_move",
        json!({"id": a, "workspace": OWN_WS}),
    );
    ok(&moved, "workspace_move");
    assert_eq!(moved["memory"]["workspace"], OWN_WS);

    let linked = dispatch_as(
        &mut ctx,
        &writer,
        "memory_link",
        json!({"from_id": a, "to_id": b, "workspace": OWN_WS}),
    );
    ok(&linked, "memory_link");
    let unlinked = dispatch_as(
        &mut ctx,
        &writer,
        "memory_unlink",
        json!({"from_id": a, "to_id": b, "workspace": OWN_WS}),
    );
    ok(&unlinked, "memory_unlink");
    assert_eq!(unlinked["unlinked"], true);

    let deleted = dispatch_as(
        &mut ctx,
        &writer,
        "memory_delete",
        json!({"id": c, "workspace": OWN_WS}),
    );
    ok(&deleted, "memory_delete");
    assert_eq!(deleted["deleted"], c);

    let batch = dispatch_as(
        &mut ctx,
        &writer,
        "memory_delete_batch",
        json!({"ids": [a, b], "workspace": OWN_WS}),
    );
    ok(&batch, "memory_delete_batch");
    assert_eq!(batch["total_deleted"], 2, "{batch}");

    let chained = dispatch_as(
        &mut ctx,
        &writer,
        "memory_link",
        json!({"from_id": root, "to_id": member, "edge_type": "supersedes", "workspace": OWN_WS}),
    );
    ok(&chained, "chain link");
    let cascade = dispatch_as(
        &mut ctx,
        &writer,
        "memory_delete",
        json!({"id": root, "workspace": OWN_WS, "cascade_chain": true}),
    );
    ok(&cascade, "own cascade");
    assert_eq!(cascade["count"], 2, "{cascade}");
}

/// Controller ruling: tools that return only catalog/permission metadata (no
/// workspace data) stay available to restricted principals, even without a
/// workspace claim. Data tools stay denied.
#[test]
fn test_catalog_metadata_tools_allowed_for_restricted_principals() {
    let mut ctx = test_ctx();
    let _foreign = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);
    let reader = create_principal("agent-a", Some(OWN_WS), PermissionSet::read_only());
    let anonymous = TransportPrincipal::anonymous_loopback();

    for principal in [&reader, &anonymous] {
        for (tool, params) in [
            ("discover_tools", json!({"detail": "names"})),
            ("permission_mode_status", json!({"tool": "memory_get"})),
        ] {
            let response = dispatch_as(&mut ctx, principal, tool, params);
            assert!(
                !ToolError::is_error_response(&response),
                "{tool} must stay available: {response}"
            );
            assert!(
                !response.to_string().contains("payroll"),
                "{tool}: {response}"
            );
        }
        let data = dispatch_as(
            &mut ctx,
            principal,
            "memory_stats",
            json!({"workspace": "default"}),
        );
        assert_eq!(
            data["error"]["code"], "permission_denied",
            "memory_stats: {data}"
        );
    }
}

#[test]
fn test_search_handlers_workspace_isolation_and_contracts() {
    use engram::mcp::handlers::search as search_handlers;

    let mut ctx = test_ctx();
    let own_id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let own_second_id = seed_memory(&ctx, "zebracorn second own note\nline two", OWN_WS);
    let foreign_id = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);

    let reader = create_principal("agent-reader", Some(OWN_WS), PermissionSet::read_only());
    let writer = create_principal("agent-writer", Some(OWN_WS), PermissionSet::standard_user());

    // 1. Direct handler call to memory_search & memory_search_compact enforces principal
    //    workspace authorization even when bypassing dispatch().
    ctx.principal = Some(reader.clone());
    let direct_unscoped = search_handlers::memory_search(&ctx, json!({"query": "zebracorn"}));
    assert_eq!(
        direct_unscoped["error"]["code"], "permission_denied",
        "direct unscoped memory_search must be denied for restricted principal: {direct_unscoped}"
    );
    let direct_foreign = search_handlers::memory_search(
        &ctx,
        json!({"query": "zebracorn", "workspace": FOREIGN_WS}),
    );
    assert_eq!(
        direct_foreign["error"]["code"], "permission_denied",
        "direct foreign memory_search must be denied: {direct_foreign}"
    );
    let direct_search =
        search_handlers::memory_search(&ctx, json!({"query": "zebracorn", "workspace": OWN_WS}));
    assert!(
        !ToolError::is_error_response(&direct_search),
        "direct memory_search in own workspace failed: {direct_search}"
    );
    assert!(
        !direct_search.to_string().contains("payroll"),
        "direct memory_search leaked foreign workspace: {direct_search}"
    );

    let direct_compact_unscoped =
        search_handlers::memory_search_compact(&ctx, json!({"query": "zebracorn"}));
    assert_eq!(
        direct_compact_unscoped["error"]["code"], "permission_denied",
        "direct unscoped memory_search_compact must be denied: {direct_compact_unscoped}"
    );
    let direct_compact = search_handlers::memory_search_compact(
        &ctx,
        json!({"query": "zebracorn", "workspace": OWN_WS}),
    );
    assert!(
        !ToolError::is_error_response(&direct_compact),
        "direct memory_search_compact failed: {direct_compact}"
    );
    assert!(
        !direct_compact.to_string().contains("payroll"),
        "direct memory_search_compact leaked foreign workspace: {direct_compact}"
    );
    ctx.principal = None;

    // 2. Case-insensitive workspace normalization in dispatch ("TENANT-A" -> "tenant-a")
    let upper_search = dispatch_as(
        &mut ctx,
        &reader,
        "memory_search",
        json!({"query": "zebracorn", "workspace": "TENANT-A"}),
    );
    assert!(
        !ToolError::is_error_response(&upper_search),
        "uppercase workspace should normalize to principal's workspace: {upper_search}"
    );

    // 3. Non-string workspace and filter bypasses are rejected
    for bad_params in [
        json!({"query": "zebracorn", "workspace": 123}),
        json!({"query": "zebracorn", "workspaces": [OWN_WS, 999]}),
        json!({"query": "zebracorn", "workspace": OWN_WS, "filter": {"workspace": FOREIGN_WS}}),
        json!({"query": "zebracorn", "workspace": OWN_WS, "filter": {"not": {"workspace": OWN_WS}}}),
    ] {
        let res = dispatch_as(&mut ctx, &reader, "memory_search", bad_params.clone());
        assert!(
            ToolError::is_error_response(&res),
            "expected error for malformed/disallowed workspace params {bad_params}: {res}"
        );
    }

    // 4. memory_expand enforces per-ID workspace access, validates ids, and is read-only
    let foreign_expand = dispatch_as(
        &mut ctx,
        &reader,
        "memory_expand",
        json!({"ids": [own_id, foreign_id], "workspace": OWN_WS}),
    );
    assert_not_found_without_leak(&foreign_expand, "memory_expand foreign_id");

    let own_state_before = row_state(&ctx, own_id);
    let own_expand = dispatch_as(
        &mut ctx,
        &reader,
        "memory_expand",
        json!({"ids": [own_id], "workspace": OWN_WS}),
    );
    assert!(
        !ToolError::is_error_response(&own_expand),
        "memory_expand own_id failed: {own_expand}"
    );
    assert_eq!(own_expand["found"], 1);
    assert_eq!(
        own_state_before,
        row_state(&ctx, own_id),
        "memory_expand is read-only and must not mutate access_count or reinforcements"
    );

    let bad_expand = dispatch_as(
        &mut ctx,
        &reader,
        "memory_expand",
        json!({"ids": [-1], "workspace": OWN_WS}),
    );
    assert_eq!(bad_expand["error"]["code"], "invalid_params");

    // 5. memory_explain_utility enforces per-ID workspace access and positive integer ID
    let foreign_utility = dispatch_as(
        &mut ctx,
        &reader,
        "memory_explain_utility",
        json!({"memory_id": foreign_id, "workspace": OWN_WS}),
    );
    assert_not_found_without_leak(&foreign_utility, "memory_explain_utility foreign_id");

    let bad_utility = dispatch_as(
        &mut ctx,
        &reader,
        "memory_explain_utility",
        json!({"memory_id": 0, "workspace": OWN_WS}),
    );
    assert_eq!(bad_utility["error"]["code"], "invalid_params");

    // 6. memory_feedback_stats on empty feedback table succeeds with 0 counts (no NULL error)
    let empty_stats = dispatch_as(
        &mut ctx,
        &reader,
        "memory_feedback_stats",
        json!({"workspace": OWN_WS}),
    );
    assert!(
        !ToolError::is_error_response(&empty_stats),
        "memory_feedback_stats on empty table failed: {empty_stats}"
    );
    assert_eq!(empty_stats["useful_count"], 0);
    assert_eq!(empty_stats["irrelevant_count"], 0);

    // 7. memory_feedback blocks cross-workspace IDs and records persisted workspace + query
    let foreign_before = row_state(&ctx, foreign_id);
    let denied_fb = dispatch_as(
        &mut ctx,
        &writer,
        "memory_feedback",
        json!({
            "query": "zebracorn",
            "memory_id": foreign_id,
            "signal": "helpful",
            "workspace": OWN_WS
        }),
    );
    assert_not_found_without_leak(&denied_fb, "memory_feedback foreign_id");
    assert_eq!(foreign_before, row_state(&ctx, foreign_id));

    let own_fb = dispatch_as(
        &mut ctx,
        &writer,
        "memory_feedback",
        json!({
            "query": "zebracorn roadmap",
            "memory_id": own_id,
            "signal": "outdated",
            "workspace": OWN_WS
        }),
    );
    assert!(
        !ToolError::is_error_response(&own_fb),
        "memory_feedback own_id failed: {own_fb}"
    );
    assert_eq!(own_fb["workspace"], OWN_WS);

    // Verify utility_feedback stored the actual query and feedback_stats counts 'outdated' as negative
    ctx.storage
        .with_connection(|conn| {
            let stored_query: Option<String> = conn.query_row(
                "SELECT query FROM utility_feedback WHERE memory_id = ?1 ORDER BY id DESC LIMIT 1",
                [own_id],
                |r| r.get(0),
            )?;
            assert_eq!(stored_query.as_deref(), Some("zebracorn roadmap"));
            Ok(())
        })
        .expect("check utility_feedback query");

    let stats_after = dispatch_as(
        &mut ctx,
        &reader,
        "memory_feedback_stats",
        json!({"workspace": OWN_WS}),
    );
    assert_eq!(stats_after["irrelevant_count"], 1);

    // 8. recent_activity RFC3339 cutoff, workspace isolation, and RFC3339 updated_at
    let activity = dispatch_as(
        &mut ctx,
        &reader,
        "recent_activity",
        json!({"timeframe": "1h", "limit": 10, "workspace": OWN_WS}),
    );
    assert!(
        !ToolError::is_error_response(&activity),
        "recent_activity failed: {activity}"
    );
    assert!(!activity.to_string().contains("payroll"));
    assert_eq!(activity["count"], 2);
    assert!(
        activity["activities"][0]["updated_at"].is_string(),
        "recent_activity should return RFC3339 updated_at string: {activity}"
    );

    let bad_activity = dispatch_as(
        &mut ctx,
        &reader,
        "recent_activity",
        json!({"timeframe": "99y", "workspace": OWN_WS}),
    );
    assert_eq!(bad_activity["error"]["code"], "invalid_params");

    // 9. memory_search explain=true with rerank=false returns object with results array,
    //    and offset pagination returns distinct slices.
    let explain_no_rerank = dispatch_as(
        &mut ctx,
        &reader,
        "memory_search",
        json!({
            "query": "zebracorn",
            "workspace": OWN_WS,
            "explain": true,
            "rerank": false
        }),
    );
    assert!(
        explain_no_rerank["results"].is_array(),
        "explain=true with rerank=false must return object with 'results' array: {explain_no_rerank}"
    );
    assert_eq!(explain_no_rerank["reranked"], false);

    let page0 = dispatch_as(
        &mut ctx,
        &reader,
        "memory_search",
        json!({"query": "zebracorn", "workspace": OWN_WS, "limit": 1, "offset": 0}),
    );
    let page1 = dispatch_as(
        &mut ctx,
        &reader,
        "memory_search",
        json!({"query": "zebracorn", "workspace": OWN_WS, "limit": 1, "offset": 1}),
    );
    assert_eq!(page0.as_array().unwrap().len(), 1);
    assert_eq!(page1.as_array().unwrap().len(), 1);
    assert_ne!(page0[0]["memory"]["id"], page1[0]["memory"]["id"]);

    let _ = own_second_id;
}

#[test]
fn test_lifecycle_and_policy_id_scoped_tools_prevent_foreign_idor() {
    use engram::mcp::handlers::{lifecycle as lifecycle_handlers, memory_crud, memory_policy};

    let mut ctx = test_ctx();
    let own_id = seed_memory(&ctx, OWN_CONTENT, OWN_WS);
    let foreign_id = seed_memory(&ctx, FOREIGN_SECRET, FOREIGN_WS);

    let own_daily = dispatch(
        &ctx,
        "memory_create_daily",
        json!({"content": "own daily note", "workspace": OWN_WS, "ttl_seconds": 3600}),
    );
    let own_daily_id = own_daily["id"].as_i64().expect("own daily id");
    let foreign_daily = dispatch(
        &ctx,
        "memory_create_daily",
        json!({"content": "payroll daily secret", "workspace": FOREIGN_WS, "ttl_seconds": 3600}),
    );
    let foreign_daily_id = foreign_daily["id"].as_i64().expect("foreign daily id");

    let scoped_admin = create_principal("agent-lifecycle", Some(OWN_WS), PermissionSet::admin());

    let policy_state = |ctx: &HandlerContext, id: i64| -> String {
        ctx.storage
            .with_connection(|conn| {
                let row: Option<Vec<rusqlite::types::Value>> = conn
                    .query_row(
                        "SELECT salience_score, retention_score, retrieval_priority,
                                reinforcement_count, contradiction_count, policy_reason, updated_at
                         FROM memory_policy WHERE memory_id = ?1",
                        [id],
                        |r| (0..7).map(|i| r.get(i)).collect(),
                    )
                    .ok();
                Ok(format!("{row:?}"))
            })
            .expect("policy state")
    };

    let foreign_before = row_state(&ctx, foreign_id);
    let foreign_daily_before = row_state(&ctx, foreign_daily_id);
    let foreign_policy_before = policy_state(&ctx, foreign_id);

    // 1. Dispatch path with valid own workspace claim but foreign target ID.
    let dispatch_attempts = [
        (
            "memory_set_lifecycle",
            json!({"id": foreign_id, "state": "archived", "workspace": OWN_WS}),
        ),
        (
            "memory_lifecycle_update",
            json!({"id": foreign_id, "action": "promote", "workspace": OWN_WS}),
        ),
        (
            "memory_lifecycle_update",
            json!({"id": foreign_id, "action": "decay", "dry_run": false, "workspace": OWN_WS}),
        ),
        (
            "memory_lifecycle_update",
            json!({"id": foreign_id, "action": "expire", "ttl_seconds": 60, "workspace": OWN_WS}),
        ),
        (
            "memory_lifecycle_update",
            json!({"id": foreign_id, "action": "transition", "state": "stale", "workspace": OWN_WS}),
        ),
        (
            "memory_score",
            json!({"id": foreign_id, "persist": true, "workspace": OWN_WS}),
        ),
        (
            "memory_score",
            json!({"id": foreign_id, "persist": false, "workspace": OWN_WS}),
        ),
        (
            "memory_promote",
            json!({"id": foreign_id, "workspace": OWN_WS}),
        ),
        (
            "memory_explain",
            json!({"id": foreign_id, "workspace": OWN_WS}),
        ),
        (
            "memory_reconcile_conflict",
            json!({"id": foreign_id, "reason": "conflict", "workspace": OWN_WS}),
        ),
        (
            "memory_promote_to_permanent",
            json!({"id": foreign_daily_id, "workspace": OWN_WS}),
        ),
        (
            "memory_boost",
            json!({"id": foreign_id, "boost_amount": 0.2, "workspace": OWN_WS}),
        ),
        (
            "memory_set_expiration",
            json!({"id": foreign_id, "ttl_seconds": 120, "workspace": OWN_WS}),
        ),
        (
            "memory_compress",
            json!({"id": foreign_id, "workspace": OWN_WS}),
        ),
        (
            "memory_decompress",
            json!({"id": foreign_id, "workspace": OWN_WS}),
        ),
        (
            "memory_compress_for_context",
            json!({"ids": [foreign_id], "workspace": OWN_WS}),
        ),
    ];

    for (tool, params) in dispatch_attempts {
        let res = dispatch_as(&mut ctx, &scoped_admin, tool, params);
        let is_denied = ToolError::is_error_response(&res) || res.get("error").is_some();
        assert!(
            is_denied,
            "{tool}: expected denial for foreign ID, got {res}"
        );
        assert!(
            !res.to_string().contains("payroll"),
            "{tool}: leaked foreign content: {res}"
        );
    }

    assert_eq!(foreign_before, row_state(&ctx, foreign_id));
    assert_eq!(foreign_daily_before, row_state(&ctx, foreign_daily_id));
    assert_eq!(foreign_policy_before, policy_state(&ctx, foreign_id));

    // 2. Direct handler calls (bypassing dispatch()) must still enforce ensure_memory_access.
    ctx.principal = Some(scoped_admin.clone());
    let direct_attempts = [
        lifecycle_handlers::memory_set_lifecycle(
            &ctx,
            json!({"id": foreign_id, "state": "archived"}),
        ),
        lifecycle_handlers::memory_lifecycle_update(
            &ctx,
            json!({"id": foreign_id, "action": "promote"}),
        ),
        memory_policy::memory_score(&ctx, json!({"id": foreign_id, "persist": true})),
        memory_policy::memory_promote(&ctx, json!({"id": foreign_id})),
        memory_policy::memory_explain(&ctx, json!({"id": foreign_id})),
        memory_policy::memory_reconcile_conflict(&ctx, json!({"id": foreign_id, "reason": "test"})),
        memory_crud::memory_promote_to_permanent(&ctx, json!({"id": foreign_daily_id})),
        memory_crud::memory_boost(&ctx, json!({"id": foreign_id, "boost_amount": 0.2})),
        memory_crud::set_expiration(&ctx, json!({"id": foreign_id, "ttl_seconds": 60})),
        memory_policy::memory_decay(&ctx, json!({"workspace": FOREIGN_WS, "dry_run": false})),
    ];
    for (idx, res) in direct_attempts.iter().enumerate() {
        let is_denied = ToolError::is_error_response(res) || res.get("error").is_some();
        assert!(is_denied, "direct call #{idx} must fail closed: {res}");
        assert!(
            !res.to_string().contains("payroll"),
            "direct call #{idx} leaked: {res}"
        );
    }
    ctx.principal = None;

    assert_eq!(foreign_before, row_state(&ctx, foreign_id));
    assert_eq!(foreign_daily_before, row_state(&ctx, foreign_daily_id));
    assert_eq!(foreign_policy_before, policy_state(&ctx, foreign_id));

    // 3. Positive controls on own_id / own_daily_id succeed for scoped principal.
    for (tool, params) in [
        (
            "memory_score",
            json!({"id": own_id, "persist": true, "workspace": OWN_WS}),
        ),
        ("memory_promote", json!({"id": own_id, "workspace": OWN_WS})),
        ("memory_explain", json!({"id": own_id, "workspace": OWN_WS})),
        (
            "memory_reconcile_conflict",
            json!({"id": own_id, "reason": "verified", "workspace": OWN_WS}),
        ),
        (
            "memory_set_lifecycle",
            json!({"id": own_id, "state": "stale", "workspace": OWN_WS}),
        ),
        (
            "memory_lifecycle_update",
            json!({"id": own_id, "action": "restore", "workspace": OWN_WS}),
        ),
        (
            "memory_promote_to_permanent",
            json!({"id": own_daily_id, "workspace": OWN_WS}),
        ),
        (
            "memory_boost",
            json!({"id": own_id, "boost_amount": 0.1, "workspace": OWN_WS}),
        ),
        (
            "memory_set_expiration",
            json!({"id": own_id, "ttl_seconds": 3600, "workspace": OWN_WS}),
        ),
        (
            "memory_compress",
            json!({"id": own_id, "workspace": OWN_WS}),
        ),
        (
            "memory_decompress",
            json!({"id": own_id, "workspace": OWN_WS}),
        ),
        (
            "memory_compress_for_context",
            json!({"ids": [own_id], "workspace": OWN_WS}),
        ),
        (
            "memory_decay",
            json!({"workspace": OWN_WS, "dry_run": false}),
        ),
    ] {
        let res = dispatch_as(&mut ctx, &scoped_admin, tool, params);
        assert!(
            !ToolError::is_error_response(&res) && res.get("error").is_none(),
            "positive control {tool} failed on own workspace: {res}"
        );
    }
    assert_eq!(
        foreign_policy_before,
        policy_state(&ctx, foreign_id),
        "memory_decay must stay scoped to OWN_WS"
    );
}

#[test]
fn persisted_sibling_scope_requires_its_own_grant_before_dedup() {
    for semantic in [true, false] {
        let mut ctx = test_ctx();
        let original = "alpha beta gamma delta epsilon";
        let target = dispatch(
            &ctx,
            "memory_create",
            json!({
                "content":original, "workspace":"team", "tags":["private"],
                "metadata":{"scope_path":"global/org:a/restricted"}
            }),
        );
        let id = target["id"].as_i64().unwrap();
        ctx.storage
            .with_connection(|conn| {
                grant_scope_access(
                    conn,
                    "agent-a",
                    "global/org:a/public",
                    "write",
                    Some("admin"),
                )?;
                grant_scope_access(conn, "agent-b", "global/org:a", "write", Some("admin"))?;
                Ok(())
            })
            .unwrap();
        ctx.principal = Some(create_principal(
            "agent-a",
            Some("team"),
            PermissionSet::standard_user(),
        ));
        let mut input = json!({
            "content":original, "workspace":"team", "tags":["injected"],
            "metadata":{"scope_path":"global/org:a/public"}, "agent_id":"agent-b",
            "dedup_mode":"merge"
        });
        if semantic {
            input["content"] = json!("alpha beta gamma delta epsilon zeta");
            input["dedup_threshold"] = json!(0.5);
        }
        for mode in ["merge", "skip", "reject"] {
            input["dedup_mode"] = json!(mode);
            let denied = dispatch(&ctx, "memory_create", input.clone());
            assert_eq!(
                denied["error"]["code"], "permission_denied",
                "{mode}: {denied}"
            );
            assert!(denied.get("id").is_none());
        }
        input["dedup_mode"] = json!("merge");
        if !semantic {
            let batch = dispatch(
                &ctx,
                "memory_create_batch",
                json!({"memories":[input.clone()]}),
            );
            assert_eq!(batch["total_failed"], 1, "{batch}");
            assert_eq!(batch["total_created"], 0, "{batch}");
            assert!(!batch.to_string().contains("private"), "{batch}");
        }
        assert_eq!(
            ctx.storage
                .connection()
                .query_row("SELECT version FROM memories WHERE id=?", [id], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        ctx.principal = Some(create_principal(
            "agent-b",
            Some("team"),
            PermissionSet::standard_user(),
        ));
        input["metadata"] = json!({"scope_path":"global/org:a/restricted"});
        let merged = dispatch(&ctx, "memory_create", input);
        assert_eq!(merged["id"], id, "{merged}");
        assert_eq!(merged["version"], 2);
    }
}

/// Stdio-owned target in `team` whose persisted scope only `agent-b` may write.
fn restricted_dedup_target(ctx: &HandlerContext) -> i64 {
    let target = dispatch(
        ctx,
        "memory_create",
        json!({
            "content":"alpha beta gamma delta epsilon", "workspace":"team", "tags":["private"],
            "metadata":{"scope_path":"global/org:a/restricted"}
        }),
    );
    ctx.storage
        .with_connection(|conn| {
            grant_scope_access(conn, "agent-a", "global/org:a/public", "write", None)?;
            grant_scope_access(conn, "agent-b", "global/org:a", "write", None)?;
            Ok(())
        })
        .unwrap();
    target["id"].as_i64().unwrap()
}

/// Request matching the restricted target exactly, or only by similarity.
fn dedup_request(
    semantic: bool,
    mode: &str,
    agent_id: Option<&str>,
    scope_path: Option<&str>,
) -> serde_json::Value {
    let mut input = json!({
        "content":"alpha beta gamma delta epsilon", "workspace":"team", "tags":["injected"],
        "dedup_mode":mode
    });
    if semantic {
        input["content"] = json!("alpha beta gamma delta epsilon zeta");
        input["dedup_threshold"] = json!(0.5);
    }
    if let Some(agent_id) = agent_id {
        input["agent_id"] = json!(agent_id);
    }
    if let Some(scope_path) = scope_path {
        input["metadata"] = json!({ "scope_path": scope_path });
    }
    input
}

/// Version of the dedup target and number of stored memories.
fn dedup_state(ctx: &HandlerContext, id: i64) -> (i64, i64) {
    ctx.storage
        .with_connection(|conn| {
            let sql = "SELECT version FROM memories WHERE id = ?1";
            let version: i64 = conn.query_row(sql, [id], |r| r.get(0))?;
            let total: i64 = conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
            Ok((version, total))
        })
        .unwrap()
}

/// Refused before the target's ID or contents are returned.
fn assert_dedup_denied(res: &serde_json::Value, case: &str) {
    assert_eq!(res["error"]["code"], "permission_denied", "{case}: {res}");
    assert!(res.get("id").is_none(), "{case}: {res}");
    assert!(!res.to_string().contains("private"), "{case}: {res}");
    assert!(!res.to_string().contains("existing_id"), "{case}: {res}");
}

#[test]
fn stored_token_without_agent_identity_cannot_dedup_against_restricted_targets() {
    let restricted = Some("global/org:a/restricted");
    for user_id in ["system", "anonymous", "", "  "] {
        for semantic in [true, false] {
            let label = format!("{user_id:?} semantic={semantic}");
            let mut ctx = test_ctx();
            let id = restricted_dedup_target(&ctx);
            let before = dedup_state(&ctx, id);
            let token = create_principal(user_id, Some("team"), PermissionSet::standard_user());
            ctx.principal = Some(token);
            for (spoof, scope_path) in [
                (None, None),
                (Some("agent-b"), None),
                (None, restricted),
                (Some("agent-b"), restricted),
            ] {
                let case = format!("{label} agent_id={spoof:?} scope_path={scope_path:?}");
                for mode in ["merge", "skip", "reject"] {
                    let input = dedup_request(semantic, mode, spoof, scope_path);
                    let res = dispatch(&ctx, "memory_create", input);
                    assert_dedup_denied(&res, &format!("{case} {mode}"));
                }
                if semantic {
                    continue; // Batch creation only deduplicates by hash.
                }
                let item = dedup_request(false, "merge", spoof, scope_path);
                let mut requests = vec![json!({ "memories": [item] })];
                if let Some(agent_id) = spoof {
                    let item = dedup_request(false, "merge", None, scope_path);
                    requests.push(json!({ "agent_id": agent_id, "memories": [item] }));
                }
                for request in requests {
                    let res = dispatch(&ctx, "memory_create_batch", request);
                    if scope_path.is_some() {
                        assert_dedup_denied(&res, &case);
                    } else {
                        assert_eq!(res["total_failed"], 1, "{case}: {res}");
                        assert_eq!(res["total_created"], 0, "{case}: {res}");
                        assert!(!res.to_string().contains("private"), "{case}: {res}");
                    }
                }
            }
            assert_eq!(dedup_state(&ctx, id), before, "{label}");
        }
    }
}

#[test]
fn local_admin_and_valid_identities_keep_their_dedup_outcomes() {
    let restricted = Some("global/org:a/restricted");
    for semantic in [true, false] {
        let mut ctx = test_ctx();
        let id = restricted_dedup_target(&ctx);
        let skip = |agent_id: Option<&str>, scope_path: Option<&str>| {
            dedup_request(semantic, "skip", agent_id, scope_path)
        };
        // Local stdio: without agent_id it is the owner; with one, that agent's grant decides.
        let owner = dispatch(&ctx, "memory_create", skip(None, None));
        assert_eq!(owner["id"], id, "{owner}");
        let granted = dispatch(&ctx, "memory_create", skip(Some("agent-b"), restricted));
        assert_eq!(granted["id"], id, "{granted}");
        let denied = dispatch(&ctx, "memory_create", skip(Some("agent-a"), None));
        assert_dedup_denied(&denied, "stdio agent-a");
        // Administrators keep bypassing grants, with or without agent_id.
        let bearer =
            TransportPrincipal::from_process_bearer(Some("Bearer fixture"), "fixture").unwrap();
        let admin = create_principal("system", Some("team"), PermissionSet::admin());
        for principal in [bearer, admin] {
            ctx.principal = Some(principal);
            for spoof in [None, Some("agent-a")] {
                let res = dispatch(&ctx, "memory_create", skip(spoof, restricted));
                assert_eq!(res["id"], id, "{res}");
            }
        }
        // A valid agent token uses its own grant, never the supplied agent_id.
        let agent_a = create_principal("agent-a", Some("team"), PermissionSet::standard_user());
        ctx.principal = Some(agent_a);
        let res = dispatch(&ctx, "memory_create", skip(Some("agent-b"), None));
        assert_dedup_denied(&res, "agent-a token");
        let agent_b = create_principal("agent-b", Some("team"), PermissionSet::standard_user());
        ctx.principal = Some(agent_b);
        let merge = dedup_request(semantic, "merge", Some("agent-a"), restricted);
        let merged = dispatch(&ctx, "memory_create", merge);
        assert_eq!(merged["id"], id, "{merged}");
        assert_eq!(merged["version"], 2, "{merged}");
    }
}

/// Consumer contract advertised by the `memory_create_batch` description: an
/// unauthorized duplicate fails only its own item while `memory_create` denies
/// the whole call, and a top-level `agent_id` is used before a per-item one.
#[test]
fn batch_dedup_denial_is_per_item_and_top_level_agent_id_takes_precedence() {
    let ctx = test_ctx();
    let id = restricted_dedup_target(&ctx);
    let before = dedup_state(&ctx, id);

    let single = dispatch(
        &ctx,
        "memory_create",
        dedup_request(false, "merge", Some("agent-a"), None),
    );
    assert_dedup_denied(&single, "single agent-a");
    assert_eq!(dedup_state(&ctx, id), before);

    let batch = dispatch(
        &ctx,
        "memory_create_batch",
        json!({
            "agent_id": "agent-a",
            "memories": [
                dedup_request(false, "merge", None, None),
                {"content": "unrelated batch note", "workspace": "team"}
            ]
        }),
    );
    assert_eq!(batch["total_failed"], 1, "{batch}");
    assert_eq!(batch["total_created"], 1, "{batch}");
    assert_eq!(batch["failed"][0]["index"], 0, "{batch}");
    assert!(batch["failed"][0]["id"].is_null(), "{batch}");
    assert_eq!(
        batch["created"][0]["content"], "unrelated batch note",
        "{batch}"
    );
    // A successful item may have visibility "private". Check the denied
    // payload itself, not a substring shared with unrelated records.
    assert_eq!(
        batch["failed"],
        json!([{"index": 0, "id": null, "error": "Unauthorized: Duplicate target not authorized"}])
    );
    assert_eq!(batch["created"][0]["tags"], json!([]));
    assert!(!batch.to_string().contains("global/org:a/restricted"));
    assert_eq!(dedup_state(&ctx, id), (before.0, before.1 + 1));

    // `skip` leaves the target unchanged, so only authorization varies below.
    let skip_as = |top_level: Option<&str>, item: Option<&str>| {
        let mut request = json!({ "memories": [dedup_request(false, "skip", item, None)] });
        if let Some(agent_id) = top_level {
            request["agent_id"] = json!(agent_id);
        }
        let res = dispatch(&ctx, "memory_create_batch", request);
        (res["total_created"].as_i64(), res["total_failed"].as_i64())
    };
    let (returned, denied) = ((Some(1), Some(0)), (Some(0), Some(1)));
    assert_eq!(skip_as(None, None), returned, "local owner");
    assert_eq!(skip_as(None, Some("agent-b")), returned, "item agent");
    assert_eq!(skip_as(None, Some("agent-a")), denied, "item agent");
    assert_eq!(
        skip_as(Some("agent-b"), Some("agent-a")),
        returned,
        "the top-level agent_id wins"
    );
    assert_eq!(
        skip_as(Some("agent-a"), Some("agent-b")),
        denied,
        "the top-level agent_id wins"
    );
    assert_eq!(dedup_state(&ctx, id), (before.0, before.1 + 1));
}

/// A memory stored without a scope lives in `global`. A named agent needs a
/// write grant on `global` itself to deduplicate against it; the local owner
/// (stdio without `agent_id`) needs none.
#[test]
fn dedup_against_an_unscoped_memory_requires_a_global_write_grant_for_named_agents() {
    let ctx = test_ctx();
    let content = "plain note stored without a scope";
    let created = dispatch(
        &ctx,
        "memory_create",
        json!({"content": content, "workspace": "team"}),
    );
    let id = created["id"].as_i64().unwrap();
    let stored_scope: String = ctx
        .storage
        .with_connection(|conn| {
            grant_scope_access(conn, "agent-a", "global/org:a", "write", None)?;
            grant_scope_access(conn, "agent-b", "global", "read", None)?;
            grant_scope_access(conn, "agent-c", "global", "write", None)?;
            Ok(
                conn.query_row("SELECT scope_path FROM memories WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(stored_scope, "global");

    let skip = |agent_id: Option<&str>| {
        let mut input = json!({"content": content, "workspace": "team", "dedup_mode": "skip"});
        if let Some(agent_id) = agent_id {
            input["agent_id"] = json!(agent_id);
        }
        dispatch(&ctx, "memory_create", input)
    };
    // A descendant grant does not cover the ancestor, and read is not write.
    for agent_id in ["agent-a", "agent-b", "agent-without-grants"] {
        assert_dedup_denied(&skip(Some(agent_id)), agent_id);
    }
    assert_eq!(skip(Some("agent-c"))["id"], id);
    assert_eq!(skip(None)["id"], id);
    assert_eq!(dedup_state(&ctx, id), (1, 1));
}
