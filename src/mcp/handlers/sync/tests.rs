use crate::auth::{AuthContext, PermissionSet, TransportPrincipal, UserId};
use crate::mcp::handlers::{dispatch, HandlerContext};
use crate::storage::{create_memory, Storage};
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use std::sync::Arc;

fn context() -> HandlerContext {
    HandlerContext {
        storage: Storage::open_in_memory().unwrap(),
        embedder: crate::embedding::create_embedder(&crate::types::EmbeddingConfig::default())
            .unwrap(),
        fuzzy_engine: Arc::new(Mutex::new(crate::search::FuzzyEngine::new())),
        search_config: crate::search::SearchConfig::default(),
        realtime: None,
        embedding_cache: Arc::new(crate::embedding::EmbeddingCache::default()),
        search_cache: Arc::new(crate::search::SearchResultCache::new(
            crate::search::AdaptiveCacheConfig::default(),
        )),
        hnsw_index: Arc::new(RwLock::new(crate::search::HnswIndex::new(
            crate::search::HnswConfig::new(128, crate::search::VectorMetric::Cosine),
        ))),
        #[cfg(feature = "meilisearch")]
        meili: None,
        #[cfg(feature = "meilisearch")]
        meili_indexer: None,
        #[cfg(feature = "meilisearch")]
        meili_sync_interval: 60,
        #[cfg(feature = "langfuse")]
        langfuse_runtime: Arc::new(tokio::runtime::Runtime::new().unwrap()),
        progress_reporter: None,
        principal: None,
    }
}

fn publish_memory(ctx: &HandlerContext, content: &str) {
    ctx.storage
        .with_transaction(|conn| {
            create_memory(
                conn,
                &crate::types::CreateMemoryInput {
                    content: content.into(),
                    memory_type: crate::types::MemoryType::Note,
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn sync_state_persists_advisory_version_without_auto_ack_from_delta() {
    let ctx = context();
    publish_memory(&ctx, "first source event");
    publish_memory(&ctx, "second source event");

    let written = dispatch(
        &ctx,
        "sync_state",
        json!({"agent_id": "replica", "update_version": 1}),
    );
    assert_eq!(written["last_sync_version"], 1, "{written}");
    assert_eq!(written["pending_changes"], 1, "{written}");
    assert!(written["last_sync_time"].is_string());

    let page = dispatch(&ctx, "sync_delta", json!({"since_version": 1}));
    assert_eq!(page["from_version"], 1, "{page}");
    assert_eq!(page["to_version"], 2, "{page}");
    let reread = dispatch(&ctx, "sync_state", json!({"agent_id": "replica"}));
    assert_eq!(
        reread, written,
        "fetching delta does not acknowledge the page"
    );

    let reset = dispatch(
        &ctx,
        "sync_state",
        json!({"agent_id": "replica", "update_version": 0}),
    );
    assert_eq!(
        reset["last_sync_version"], 0,
        "explicit rollback/reset remains supported: {reset}"
    );
    assert_eq!(reset["pending_changes"], 2);
}

#[test]
fn sync_state_rejects_invalid_advisory_versions_without_writing() {
    let ctx = context();
    publish_memory(&ctx, "version one");
    ctx.storage
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO agent_sync_state (agent_id, last_sync_version, last_sync_at)
                     VALUES ('replica', 1, '2020-01-01T00:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    for bad in [
        json!(2),
        json!(-1),
        json!("1"),
        json!(null),
        json!(false),
        json!(1.5),
    ] {
        let rejected = dispatch(
            &ctx,
            "sync_state",
            json!({"agent_id": "replica", "update_version": bad}),
        );
        assert!(
            rejected.get("error").is_some(),
            "accepted {bad}: {rejected}"
        );
    }
    let actual = dispatch(&ctx, "sync_state", json!({"agent_id": "replica"}));
    assert_eq!(actual["last_sync_version"], 1, "{actual}");
    assert_eq!(actual["last_sync_time"], "2020-01-01T00:00:00Z", "{actual}");
}

#[test]
fn sync_state_rejects_cross_agent_access_and_unscoped_principals() {
    let mut ctx = context();
    let owner = UserId::from_string("owner");
    publish_memory(&ctx, "version one");
    ctx.principal = Some(TransportPrincipal::StoredToken(AuthContext::new(
        UserId::from_string("other"),
        PermissionSet::standard_user(),
    )));
    for args in [
        json!({"agent_id": "owner"}),
        json!({"agent_id": "owner", "update_version": 1}),
    ] {
        let rejected = dispatch(&ctx, "sync_state", args);
        assert_eq!(rejected["error"]["code"], "permission_denied", "{rejected}");
    }

    ctx.principal = Some(TransportPrincipal::StoredToken(
        AuthContext::with_namespace(
            owner.clone(),
            PermissionSet::standard_user(),
            "default".into(),
        ),
    ));
    let restricted = dispatch(
        &ctx,
        "sync_state",
        json!({"agent_id": "owner", "update_version": 1, "workspace": "default"}),
    );
    assert_eq!(
        restricted["error"]["code"], "permission_denied",
        "{restricted}"
    );
    ctx.principal = Some(TransportPrincipal::anonymous_loopback());
    let anonymous = dispatch(&ctx, "sync_state", json!({"agent_id": "owner"}));
    assert_eq!(
        anonymous["error"]["code"], "permission_denied",
        "{anonymous}"
    );

    ctx.principal = Some(TransportPrincipal::StoredToken(AuthContext::new(
        owner,
        PermissionSet::standard_user(),
    )));
    let before = dispatch(&ctx, "sync_state", json!({"agent_id": "owner"}));
    assert_eq!(
        before["last_sync_version"], 0,
        "unauthorized calls must not leave effects: {before}"
    );
    let saved = dispatch(
        &ctx,
        "sync_state",
        json!({"agent_id": "owner", "update_version": 1}),
    );
    assert_eq!(saved["last_sync_version"], 1, "{saved}");

    ctx.principal = Some(TransportPrincipal::StoredToken(AuthContext::system()));
    let admin = dispatch(&ctx, "sync_state", json!({"agent_id": "owner"}));
    assert_eq!(admin["last_sync_version"], 1, "{admin}");
}

/// Consumer contract advertised by the `sync_state` description: the
/// checkpoint is global, so a workspace-bound token cannot reach even its own
/// agent ID, while local callers and the process bearer may name any agent.
#[test]
fn sync_state_checkpoint_is_global_not_workspace_scoped() {
    let mut ctx = context();
    publish_memory(&ctx, "version one");
    ctx.principal = Some(TransportPrincipal::StoredToken(
        AuthContext::with_namespace(
            UserId::from_string("owner"),
            PermissionSet::standard_user(),
            "default".into(),
        ),
    ));
    for args in [
        json!({"agent_id": "owner"}),
        json!({"agent_id": "owner", "workspace": "default"}),
        json!({"agent_id": "owner", "update_version": 1}),
    ] {
        let denied = dispatch(&ctx, "sync_state", args.clone());
        assert_eq!(
            denied["error"]["code"], "permission_denied",
            "{args}: {denied}"
        );
    }

    ctx.principal = None;
    let untouched = dispatch(&ctx, "sync_state", json!({"agent_id": "owner"}));
    assert_eq!(untouched["last_sync_version"], 0, "{untouched}");
    assert_eq!(untouched["pending_changes"], 1, "{untouched}");

    ctx.principal =
        Some(TransportPrincipal::from_process_bearer(Some("Bearer fixture"), "fixture").unwrap());
    let saved = dispatch(
        &ctx,
        "sync_state",
        json!({"agent_id": "owner", "update_version": 1}),
    );
    assert_eq!(saved["last_sync_version"], 1, "{saved}");
    assert_eq!(saved["pending_changes"], 0, "{saved}");
}

#[test]
fn sync_state_surfaces_storage_failures_instead_of_reporting_default_version() {
    let ctx = context();
    ctx.storage
        .with_connection(|conn| {
            conn.execute("DROP TABLE agent_sync_state", [])?;
            Ok(())
        })
        .unwrap();
    let read = dispatch(&ctx, "sync_state", json!({"agent_id": "replica"}));
    assert!(
        read.get("error").is_some(),
        "storage failure masked as a new replica: {read}"
    );
}

#[test]
fn memory_garden_invalidates_search_and_vector_index_after_publishing_delete() {
    let ctx = context();
    let created = dispatch(
        &ctx,
        "memory_create",
        json!({
            "content": "gardenwarm keyword fixture",
            "importance": 0.01,
            "tier": "daily",
            "ttl_seconds": 86400
        }),
    );
    let id = created["id"].as_i64().unwrap();
    ctx.hnsw_index.write().insert(id, &[1.0; 128]);
    assert!(ctx.hnsw_index.read().contains(&id));
    let query = json!({"query": "gardenwarm", "strategy": "keyword", "workspace": "default"});
    let before = dispatch(&ctx, "memory_search", query.clone());
    assert_eq!(before[0]["memory"]["id"], id, "{before}");
    assert_eq!(dispatch(&ctx, "memory_search", query.clone()), before);

    let garden = dispatch(
        &ctx,
        "memory_garden",
        json!({"workspace": "default", "dry_run": false}),
    );
    assert_eq!(garden["memories_pruned"], 1, "{garden}");
    assert_eq!(dispatch(&ctx, "memory_search", query), json!([]));
    assert!(!ctx.hnsw_index.read().contains(&id));
    let after = dispatch(&ctx, "sync_delta", json!({"since_version": 1}));
    assert_eq!(after["deleted"], json!([id]), "{after}");
    assert_eq!(after["to_version"], 2, "{after}");
}

#[test]
fn replication_recover_rejects_verify_integrity_false() {
    let ctx = context();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("recovered.db");
    let resp = dispatch(
        &ctx,
        "replication_recover",
        json!({
            "target_db_path": target.to_string_lossy(),
            "verify_integrity": false
        }),
    );
    let err = resp
        .get("error")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(
        err.contains("verify_integrity"),
        "ADR #9: replication_recover must reject verify_integrity=false, got: {resp}"
    );
    assert!(
        !target.exists(),
        "rejected recovery must not create target file"
    );
}
