#[allow(unused_macros)]
macro_rules! engram_server_only {
    ($($tt:tt)*) => {};
}

#[allow(unused_imports)]
pub(crate) use engram_server_only;

#[allow(dead_code)]
fn main() {}

crate::engram_server_only! {
    use crate::*;

    fn test_handler() -> EngramHandler {
        let storage = Storage::open_in_memory().unwrap();
        let embedder = create_embedder(&EmbeddingConfig::default()).unwrap();
        let (progress_tx, _progress_rx) = std::sync::mpsc::channel();
        EngramHandler {
            storage: storage.clone(),
            search_cache: Arc::new(engram::search::result_cache::SearchResultCache::new(
                Default::default(),
            )),
            embedder: embedder.clone(),
            fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
            search_config: SearchConfig::default(),
            realtime: None,
            embedding_cache: Arc::new(engram::embedding::EmbeddingCache::default()),
            hnsw_index: Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
                engram::search::HnswConfig::new(
                    embedder.dimensions(),
                    engram::search::VectorMetric::Cosine,
                ),
            ))),
            #[cfg(feature = "langfuse")]
            langfuse_runtime: Arc::new(
                tokio::runtime::Runtime::new().expect("Failed to create Langfuse runtime"),
            ),
            #[cfg(feature = "meilisearch")]
            meili: None,
            #[cfg(feature = "meilisearch")]
            meili_indexer: None,
            #[cfg(feature = "meilisearch")]
            meili_sync_interval: 300,
            #[cfg(feature = "hooks")]
            hook_manager: None,
            progress_tx,
            subscriptions: Arc::new(engram::mcp::ResourceSubscriptionManager::new()),
        }
    }

    #[test]
    fn test_tool_ingest_document_idempotent() {
        use tempfile::tempdir;

        let dir = tempdir().unwrap();
        let file_path = dir.path().join("doc.md");
        std::fs::write(&file_path, "# Title\n\nHello world.\n").unwrap();

        let handler = test_handler();

        let first = handler.handle_tool_call(
            "memory_ingest_document",
            json!({
                "path": file_path.to_string_lossy(),
                "format": "md"
            }),
            None,
            None,
        );
        assert!(first.get("error").is_none(), "first ingest error: {first}");
        assert!(
            first
                .get("chunks_created")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                > 0
        );

        let second = handler.handle_tool_call(
            "memory_ingest_document",
            json!({
                "path": file_path.to_string_lossy(),
                "format": "md"
            }),
            None,
            None,
        );
        assert!(
            second.get("error").is_none(),
            "second ingest error: {second}"
        );
        assert_eq!(
            second
                .get("chunks_created")
                .and_then(|v| v.as_u64())
                .unwrap_or(1),
            0
        );
    }

    /// Verifies that `enable_hooks()` populates the manager and that
    /// `trigger_hook(PostToolUse, …)` succeeds with hooks enabled and is a
    /// silent no-op when disabled. Indirectly validates the wiring used by
    /// the `CALL_TOOL` dispatch path.
    #[cfg(feature = "hooks")]
    #[test]
    fn test_hook_wiring() {
        use engram::hooks::{HookContext, HookResult, LifecycleHook};

        let mut handler = test_handler();
        assert!(
            handler.hook_manager.is_none(),
            "hooks should start disabled"
        );

        handler.enable_hooks();
        assert!(
            handler.hook_manager.is_some(),
            "enable_hooks should populate the manager"
        );

        let mut ctx = HookContext::new(Some("test-session".into()), Some("default".into()));
        ctx.metadata
            .insert("tool_name".into(), json!("memory_create"));
        handler.trigger_hook(LifecycleHook::PostToolUse, ctx);

        let stop_context = HookContext::new(Some("test-session".into()), Some("default".into()));
        let stop_results = handler
            .hook_manager
            .as_ref()
            .expect("hook manager should be enabled")
            .trigger(LifecycleHook::Stop, &stop_context)
            .expect("Stop hook should run without error");
        assert!(
            matches!(stop_results.as_slice(), [HookResult::Continue]),
            "Stop hook should be registered and continue, got {stop_results:?}"
        );
    }

    #[cfg(feature = "hooks")]
    #[test]
    fn test_initialize_drains_session_start_pending_injections_per_workspace() {
        use engram::storage::pending_injections;

        let mut handler = test_handler();
        handler.enable_hooks();

        handler
            .storage
            .with_connection(|conn| {
                pending_injections::enqueue(
                    conn,
                    "ws-alpha",
                    r#"{"source_session_id":"s-1","ended_at":"2026-01-01T00:00:00Z","notes":"alpha handoff","notes_truncated":false}"#,
                    Some("s-1"),
                    None,
                )?;
                pending_injections::enqueue(
                    conn,
                    "ws-beta",
                    r#"{"source_session_id":"s-2","ended_at":"2026-01-01T00:00:00Z","notes":"beta handoff","notes_truncated":false}"#,
                    Some("s-2"),
                    None,
                )?;
                Ok(())
            })
            .unwrap();

        let init_req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(1)),
            method: methods::INITIALIZE.to_string(),
            params: json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "workspace": "ws-alpha",
                "session_id": "s-next"
            }),
        };

        let resp = handler.handle_request_as(init_req, None);
        let result = resp.result.expect("initialize result");
        let injection = result
            .get("pending_injections")
            .expect("pending_injections field should be attached on SessionStart");
        assert_eq!(injection.get("workspace"), Some(&json!("ws-alpha")));
        assert_eq!(injection.get("count"), Some(&json!(1)));

        let (alpha_left, beta_left) = handler
            .storage
            .with_connection(|conn| {
                Ok((
                    pending_injections::pending_count(conn, "ws-alpha")?,
                    pending_injections::pending_count(conn, "ws-beta")?,
                ))
            })
            .unwrap();
        assert_eq!(alpha_left, 0, "ws-alpha queue should be drained");
        assert_eq!(beta_left, 1, "ws-beta queue must remain untouched");
    }

    #[cfg(feature = "hooks")]
    #[test]
    fn test_call_tool_post_tool_use_enforces_workspace_scoping() {
        use engram::auth::{PermissionSet, TokenClaims, TransportPrincipal, UserId};
        use engram::storage::queries::{create_memory, get_policy_record};
        use std::collections::HashMap;

        let mut handler = test_handler();
        handler.enable_hooks();

        let (alpha_mem, beta_mem) = handler
            .storage
            .with_connection(|conn| {
                let alpha = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "alpha scoped note".to_string(),
                        memory_type: MemoryType::Note,
                        tags: vec![],
                        metadata: HashMap::new(),
                        importance: None,
                        scope: Default::default(),
                        workspace: Some("ws-alpha".to_string()),
                        tier: Default::default(),
                        defer_embedding: true,
                        ttl_seconds: None,
                        dedup_mode: Default::default(),
                        dedup_threshold: None,
                        event_time: None,
                        event_duration_seconds: None,
                        trigger_pattern: None,
                        summary_of_id: None,
                        media_url: None,
                    },
                )?;
                let beta = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "beta scoped note".to_string(),
                        memory_type: MemoryType::Note,
                        tags: vec![],
                        metadata: HashMap::new(),
                        importance: None,
                        scope: Default::default(),
                        workspace: Some("ws-beta".to_string()),
                        tier: Default::default(),
                        defer_embedding: true,
                        ttl_seconds: None,
                        dedup_mode: Default::default(),
                        dedup_threshold: None,
                        event_time: None,
                        event_duration_seconds: None,
                        trigger_pattern: None,
                        summary_of_id: None,
                        media_url: None,
                    },
                )?;
                Ok((alpha, beta))
            })
            .unwrap();

        // Even when memory_expand returns memories from both workspaces,
        // PostToolUse must scope reinforcement strictly to the active workspace
        // ("ws-alpha") rather than reinforcing foreign workspace memories.
        let call_req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(2)),
            method: methods::CALL_TOOL.to_string(),
            params: json!({
                "name": "memory_expand",
                "arguments": {
                    "ids": [alpha_mem.id, beta_mem.id],
                    "workspace": "ws-alpha",
                    "session_id": "sess-1"
                }
            }),
        };

        let _resp = handler.handle_request_as(call_req, None);

        // Also verify that a namespace-bound principal always overrides any
        // caller-supplied workspace parameter during hook workspace resolution.
        let principal = TransportPrincipal::from_token_claims(TokenClaims {
            user_id: UserId::from_string("user-alpha"),
            key_id: "key-alpha".to_string(),
            permissions: PermissionSet::admin(),
            namespace: Some("ws-alpha".to_string()),
            issued_at: chrono::Utc::now(),
            expires_at: None,
        })
        .unwrap();
        assert_eq!(
            resolve_hook_workspace(&json!({"workspace": "ws-beta"}), Some(&principal)),
            Some("ws-alpha".to_string())
        );

        let (alpha_policy, beta_policy) = handler
            .storage
            .with_connection(|conn| {
                Ok((
                    get_policy_record(conn, alpha_mem.id)?.expect("alpha policy record"),
                    get_policy_record(conn, beta_mem.id)?.expect("beta policy record"),
                ))
            })
            .unwrap();

        assert_eq!(
            alpha_policy.reinforcement_count, 1,
            "memory in ws-alpha should be reinforced by PostToolUse"
        );
        assert_eq!(
            beta_policy.reinforcement_count, 0,
            "memory in ws-beta must NOT be reinforced when PostToolUse is scoped to ws-alpha"
        );
    }

    #[test]
    fn test_resource_subscription_enforces_principal_workspace() {
        use engram::auth::{PermissionSet, TokenClaims, TransportPrincipal, UserId};

        let handler = test_handler();
        let principal = TransportPrincipal::from_token_claims(TokenClaims {
            user_id: UserId::from_string("user-alpha"),
            key_id: "key-alpha".to_string(),
            permissions: PermissionSet::admin(),
            namespace: Some("ws-alpha".to_string()),
            issued_at: chrono::Utc::now(),
            expires_at: None,
        })
        .unwrap();
        let request = |method: &str, uri: &str| McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(1)),
            method: method.to_string(),
            params: json!({ "uri": uri }),
        };

        for method in [methods::SUBSCRIBE_RESOURCE, methods::UNSUBSCRIBE_RESOURCE] {
            let foreign = handler.handle_request_as(
                request(method, "engram://workspace/ws-beta/memories"),
                Some(principal.clone()),
            );
            assert!(
                foreign.error.is_some(),
                "{method} on a foreign workspace must be denied for a restricted principal"
            );

            let own = handler.handle_request_as(
                request(method, "engram://workspace/ws-alpha/memories"),
                Some(principal.clone()),
            );
            assert!(own.error.is_none(), "{method} on the principal's workspace must succeed");
        }

        let unrestricted = handler.handle_request_as(
            request(methods::SUBSCRIBE_RESOURCE, "engram://workspace/ws-beta/memories"),
            None,
        );
        assert!(unrestricted.error.is_none(), "stdio/local owner stays unrestricted");
    }

    fn storage_with_one_embedded_memory(
        embedder: &Arc<dyn engram::embedding::Embedder>,
    ) -> (Storage, i64) {
        let storage = Storage::open_in_memory().unwrap();
        let id = storage
            .with_connection(|conn| {
                let input = CreateMemoryInput {
                    content: "warm me up".to_string(),
                    memory_type: MemoryType::Note,
                    tags: vec![],
                    metadata: Default::default(),
                    importance: None,
                    scope: Default::default(),
                    workspace: None,
                    tier: Default::default(),
                    defer_embedding: true,
                    ttl_seconds: None,
                    dedup_mode: Default::default(),
                    dedup_threshold: None,
                    event_time: None,
                    event_duration_seconds: None,
                    trigger_pattern: None,
                    summary_of_id: None,
                    media_url: None,
                };
                let id = engram::storage::queries::create_memory(conn, &input)?.id;
                engram::embedding::enqueue_embedding_job(conn, id)?;
                let embedding = embedder.embed(&input.content)?;
                engram::embedding::persist_computed_embedding(
                    conn,
                    id,
                    &input.content,
                    &embedding,
                    embedder.model_name(),
                )?;
                Ok(id)
            })
            .unwrap();
        (storage, id)
    }

    #[test]
    fn hnsw_switch_defaults_off_and_follows_the_flag() {
        use clap::Parser;
        let off = Args::try_parse_from(["engram-server"]).unwrap();
        assert!(!off.hnsw_enabled);
        assert!(!search_config_for(off.hnsw_enabled).hnsw_enabled);

        let on = Args::try_parse_from(["engram-server", "--hnsw-enabled"]).unwrap();
        assert!(on.hnsw_enabled);
        assert!(search_config_for(on.hnsw_enabled).hnsw_enabled);
    }

    #[test]
    fn handler_warms_the_index_only_when_hnsw_is_enabled() {
        let embedder = create_embedder(&EmbeddingConfig::default()).unwrap();
        for enabled in [false, true] {
            let (storage, id) = storage_with_one_embedded_memory(&embedder);
            // Also seed a second memory persisted under a foreign model name with the same
            // dimensions to verify V-10 model isolation during EngramHandler::new warmup.
            let foreign_id = storage
                .with_connection(|conn| {
                    let input = CreateMemoryInput {
                        content: "foreign vector space".to_string(),
                        memory_type: MemoryType::Note,
                        tags: vec![],
                        metadata: Default::default(),
                        importance: None,
                        scope: Default::default(),
                        workspace: None,
                        tier: MemoryTier::Permanent,
                        defer_embedding: true,
                        ttl_seconds: None,
                        dedup_mode: Default::default(),
                        dedup_threshold: None,
                        event_time: None,
                        event_duration_seconds: None,
                        trigger_pattern: None,
                        summary_of_id: None,
                        media_url: None,
                    };
                    let fid = engram::storage::queries::create_memory(conn, &input)?.id;
                    engram::embedding::enqueue_embedding_job(conn, fid)?;
                    let embedding = embedder.embed(&input.content)?;
                    engram::embedding::persist_computed_embedding(
                        conn,
                        fid,
                        &input.content,
                        &embedding,
                        "foreign-other-model",
                    )?;
                    Ok(fid)
                })
                .unwrap();

            let (progress_tx, _rx) = std::sync::mpsc::channel();
            let handler = EngramHandler::new(
                storage,
                embedder.clone(),
                progress_tx,
                search_config_for(enabled),
            );
            assert_eq!(handler.search_config.hnsw_enabled, enabled);
            assert_eq!(
                handler.hnsw_index.read().contains(&id),
                enabled,
                "warmup must run iff hnsw_enabled (enabled={enabled})"
            );
            assert!(
                !handler.hnsw_index.read().contains(&foreign_id),
                "foreign model embedding must never be loaded into active model HNSW index"
            );
        }
    }

    /// Backdates the expiry of one memory, so that the next cleanup removes it.
    fn expire_memory(handler: &EngramHandler, id: i64) {
        handler
            .storage
            .with_transaction(|conn| {
                let sql = "UPDATE memories SET expires_at = '2000-01-01T00:00:00Z' WHERE id = ?1";
                assert_eq!(conn.execute(sql, [id])?, 1);
                Ok(())
            })
            .unwrap();
    }

    /// Runs the function that the `memory-cleanup` thread calls on every interval.
    #[test]
    fn cleanup_cycle_drops_expired_results_but_keeps_search_feedback() {
        let embedder = create_embedder(&EmbeddingConfig::default()).unwrap();
        let (progress_tx, _rx) = std::sync::mpsc::channel();
        let handler = EngramHandler::new(
            Storage::open_in_memory().unwrap(),
            embedder,
            progress_tx,
            search_config_for(true),
        );
        let cache = &handler.search_cache;
        let run_cycle = || {
            run_memory_cleanup_cycle_logged(
                &handler.storage,
                Some(handler.hnsw_index.as_ref()),
                cache,
                handler.embedder.model_name(),
            );
        };
        let call = |tool: &str, params: Value| {
            let response = handler.handle_tool_call(tool, params, None, None);
            assert!(response.get("error").is_none(), "{tool}: {response}");
            response
        };
        let create = |params: Value| call("memory_create", params)["id"].as_i64().unwrap();
        let search = |query: &str| -> Vec<i64> {
            let params = json!({
                "query": query,
                "workspace": "default",
                "strategy": "semantic",
                "rerank": false
            });
            let hits = call("memory_search", params);
            let hits = hits.as_array().expect("search results");
            hits.iter()
                .map(|hit| hit["memory"]["id"].as_i64().unwrap())
                .collect()
        };
        // Whether the query is answered with the listing of a similar one.
        let adopts = |query: &str| {
            let before = cache.stats().semantic_hits;
            search(query);
            cache.stats().semantic_hits > before
        };
        let reject = |query: &str| {
            let params = json!({"query": query, "workspace": "default", "positive": false});
            call("search_cache_feedback", params);
        };

        let kept = create(json!({"content": "shared topic kept", "workspace": "default"}));
        let expiring = create(json!({
            "content": "shared topic expiring",
            "workspace": "default",
            "tier": "daily",
            "ttl_seconds": 3600
        }));

        // The embedder ignores punctuation and the cache key does not, so these
        // are distinct queries with the same embedding.
        let (source, rejected) = ("shared topic", "shared-topic");
        let (judged_later, bystander) = ("shared/topic", "shared, topic");
        assert!(!adopts(source));
        assert!(adopts(rejected));
        reject(rejected);
        assert!(!adopts(rejected), "rejected before any cleanup");
        assert!(adopts(judged_later));

        // Nothing has expired yet, so the cycle must leave everything alone.
        let entries = cache.stats().entries;
        run_cycle();
        assert_eq!(cache.stats().entries, entries);
        assert!(handler.hnsw_index.read().contains(&expiring));

        expire_memory(&handler, expiring);
        assert!(search(source).contains(&expiring), "still served from the cache");

        run_cycle();

        let expired_left = handler
            .storage
            .with_connection(engram::storage::queries::count_expired_memories)
            .unwrap();
        assert_eq!(expired_left, 0);
        assert_eq!(cache.stats().entries, 0);
        assert!(!handler.hnsw_index.read().contains(&expiring));
        assert!(handler.hnsw_index.read().contains(&kept));
        assert_eq!(search(source), [kept]);

        // `clear` instead of `invalidate_all` would forget both of these.
        assert!(!adopts(rejected), "the rejection must survive the cleanup");
        reject(judged_later);
        assert!(!adopts(judged_later), "late feedback must still find the adoption");
        assert!(adopts(bystander), "other queries may adopt the new listing");
    }

    /// Limit for every wait on the cleanup thread. Only a failure takes this long.
    const CLEANUP_WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

    /// A handler whose only cached listing still holds a memory that has expired.
    struct ExpiredListing {
        handler: EngramHandler,
        kept: i64,
        expired: i64,
    }

    impl ExpiredListing {
        fn new(hnsw_enabled: bool) -> Self {
            let (progress_tx, _) = std::sync::mpsc::channel();
            let handler = EngramHandler::new(
                Storage::open_in_memory().unwrap(),
                create_embedder(&EmbeddingConfig::default()).unwrap(),
                progress_tx,
                search_config_for(hnsw_enabled),
            );
            let create = |params: Value| {
                let memory = handler.handle_tool_call("memory_create", params, None, None);
                memory["id"].as_i64().unwrap_or_else(|| panic!("memory_create: {memory}"))
            };
            let kept = create(json!({"content": "shared topic kept", "workspace": "default"}));
            let expired = create(json!({
                "content": "shared topic expiring",
                "workspace": "default",
                "tier": "daily",
                "ttl_seconds": 3600
            }));
            // Fill the index even if HNSW is disabled, so that touching it shows.
            handler
                .storage
                .with_connection(|conn| {
                    engram::search::warmup_hnsw_for_model(
                        conn,
                        &mut handler.hnsw_index.write(),
                        handler.embedder.model_name(),
                    )
                })
                .unwrap();

            let listing = Self { handler, kept, expired };
            let found = listing.search();
            assert!(found.contains(&kept) && found.contains(&expired), "{found:?}");
            expire_memory(&listing.handler, expired);
            listing.assert_untouched();
            listing
        }

        /// Runs static DDL. Statements with values must bind them instead.
        fn execute(&self, sql: &'static str) {
            self.handler
                .storage
                .with_connection(|conn| Ok(conn.execute_batch(sql)?))
                .unwrap();
        }

        fn search(&self) -> Vec<i64> {
            let params = json!({
                "query": "shared topic",
                "workspace": "default",
                "strategy": "semantic",
                "rerank": false
            });
            let hits = self.handler.handle_tool_call("memory_search", params, None, None);
            hits.as_array()
                .unwrap_or_else(|| panic!("memory_search: {hits}"))
                .iter()
                .map(|hit| hit["memory"]["id"].as_i64().unwrap())
                .collect()
        }

        fn expired_left(&self) -> i64 {
            self.handler
                .storage
                .with_connection(engram::storage::queries::count_expired_memories)
                .unwrap()
        }

        fn cached_listings(&self) -> usize {
            self.handler.search_cache.stats().entries
        }

        fn is_indexed(&self, id: i64) -> bool {
            self.handler.hnsw_index.read().contains(&id)
        }

        /// No cleanup has taken effect: not in the database, cache or index.
        fn assert_untouched(&self) {
            assert_eq!(self.expired_left(), 1);
            assert_eq!(self.cached_listings(), 1);
            assert!(self.is_indexed(self.expired));
        }
    }

    /// The real `memory-cleanup` thread, with intervals that end on request.
    struct SteppedCleanup {
        supervisor: BackgroundSupervisor,
        waiting: std::sync::mpsc::Receiver<std::time::Duration>,
        end_interval: std::sync::mpsc::Sender<()>,
    }

    impl SteppedCleanup {
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

        /// Returns once the thread waits for its first interval.
        fn start(handler: &EngramHandler) -> Self {
            let (waiting_tx, waiting) = std::sync::mpsc::channel();
            let (end_interval, interval_ended) = std::sync::mpsc::channel();
            let mut supervisor = BackgroundSupervisor::new();
            spawn_memory_cleanup(
                &mut supervisor,
                handler,
                Self::INTERVAL,
                move |token: &ShutdownToken, interval: std::time::Duration| {
                    waiting_tx.send(interval).is_ok()
                        && interval_ended.recv_timeout(CLEANUP_WAIT_LIMIT).is_ok()
                        && !token.is_shutting_down()
                },
            );
            let cleanup = Self { supervisor, waiting, end_interval };
            cleanup.expect_waiting();
            cleanup
        }

        fn expect_waiting(&self) {
            let interval = self
                .waiting
                .recv_timeout(CLEANUP_WAIT_LIMIT)
                .expect("the cleanup thread must wait for its next interval");
            assert_eq!(interval, Self::INTERVAL);
        }

        /// Ends the interval. The thread waits again only after a whole cycle.
        fn run_cycle(&self) {
            self.end_interval.send(()).expect("the cleanup thread must be alive");
            self.expect_waiting();
        }

        fn stop(self) {
            let Self { mut supervisor, end_interval, .. } = self;
            drop(end_interval);
            assert!(!supervisor.shutdown_and_drain(CLEANUP_WAIT_LIMIT).has_live_local_writer);
        }
    }

    #[test]
    fn cleanup_thread_syncs_the_index_only_when_hnsw_is_enabled() {
        for hnsw_enabled in [false, true] {
            let listing = ExpiredListing::new(hnsw_enabled);
            let cleanup = SteppedCleanup::start(&listing.handler);
            listing.assert_untouched();

            cleanup.run_cycle();

            assert_eq!(listing.expired_left(), 0);
            assert_eq!(listing.cached_listings(), 0, "hnsw_enabled={hnsw_enabled}");
            assert_eq!(
                listing.is_indexed(listing.expired),
                !hnsw_enabled,
                "the thread must sync the index iff hnsw_enabled ({hnsw_enabled})"
            );
            assert!(listing.is_indexed(listing.kept));
            assert_eq!(listing.search(), [listing.kept]);
            cleanup.stop();
        }
    }

    #[test]
    fn cleanup_thread_keeps_the_cache_when_a_cycle_fails_and_then_retries() {
        let listing = ExpiredListing::new(true);
        // Fails after the memory was marked as deleted, so that must roll back.
        listing.execute(
            "CREATE TRIGGER fail_cleanup BEFORE INSERT ON memory_events
             WHEN NEW.event_type = 'deleted'
             BEGIN SELECT RAISE(ABORT, 'injected cleanup failure'); END;",
        );
        let cleanup = SteppedCleanup::start(&listing.handler);

        cleanup.run_cycle();
        listing.assert_untouched();

        listing.execute("DROP TRIGGER fail_cleanup");
        cleanup.run_cycle();
        assert_eq!(listing.expired_left(), 0);
        assert_eq!(listing.cached_listings(), 0);
        assert!(!listing.is_indexed(listing.expired));
        cleanup.stop();
    }

    /// The real timer, as in `main`, wrapped only to report what the thread does:
    /// the supervisor logs a worker's panic but does not return it.
    #[test]
    fn cleanup_thread_follows_the_real_interval_and_stops_on_shutdown() {
        use std::sync::mpsc::{channel, Receiver, Sender};
        use std::time::Duration;

        #[derive(Debug, PartialEq)]
        enum Event {
            /// About to call `wait_interval`.
            Waiting(Duration),
            /// `wait_interval` returned `keep_running`.
            Returned { keep_running: bool, shutting_down: bool },
            Exited { panicked: bool },
        }

        /// Owned by the thread, so dropping it reports how the thread ended.
        struct Reporter(Sender<Event>);

        impl Reporter {
            fn send(&self, event: Event) {
                // The receiver is gone only if the test has already failed.
                let _ = self.0.send(event);
            }
        }

        impl Drop for Reporter {
            fn drop(&mut self) {
                self.send(Event::Exited { panicked: std::thread::panicking() });
            }
        }

        let start = |listing: &ExpiredListing, interval: Duration| {
            let (events_tx, events) = channel();
            let reporter = Reporter(events_tx);
            let mut supervisor = BackgroundSupervisor::new();
            spawn_memory_cleanup(
                &mut supervisor,
                &listing.handler,
                interval,
                move |token: &ShutdownToken, interval: Duration| {
                    reporter.send(Event::Waiting(interval));
                    let keep_running = token.wait_interval(interval);
                    let shutting_down = token.is_shutting_down();
                    reporter.send(Event::Returned { keep_running, shutting_down });
                    keep_running
                },
            );
            (supervisor, events)
        };
        let next = |events: &Receiver<Event>| {
            events
                .recv_timeout(CLEANUP_WAIT_LIMIT)
                .expect("the cleanup thread must report its next step in time")
        };
        // Once the thread is done its sender is gone, so collecting cannot block.
        let stop = |mut supervisor: BackgroundSupervisor, events: Receiver<Event>| {
            assert!(!supervisor.shutdown_and_drain(CLEANUP_WAIT_LIMIT).has_live_local_writer);
            events.into_iter().collect::<Vec<_>>()
        };

        let interval = Duration::from_millis(1);
        let listing = ExpiredListing::new(true);
        let (supervisor, events) = start(&listing, interval);
        assert_eq!(next(&events), Event::Waiting(interval));
        let elapsed = Event::Returned { keep_running: true, shutting_down: false };
        assert_eq!(next(&events), elapsed);
        // The thread waits again only after a whole cycle.
        assert_eq!(next(&events), Event::Waiting(interval));
        assert_eq!(listing.expired_left(), 0);
        assert_eq!(listing.cached_listings(), 0);
        assert!(!listing.is_indexed(listing.expired));
        assert_eq!(stop(supervisor, events).last(), Some(&Event::Exited { panicked: false }));

        // Shutdown must neither wait for a long interval nor run a last cycle.
        let interval = Duration::from_secs(3600);
        let listing = ExpiredListing::new(true);
        let (supervisor, events) = start(&listing, interval);
        assert_eq!(next(&events), Event::Waiting(interval));
        listing.assert_untouched();
        assert_eq!(
            stop(supervisor, events),
            [
                Event::Returned { keep_running: false, shutting_down: true },
                Event::Exited { panicked: false },
            ]
        );
        listing.assert_untouched();
    }

    #[cfg(feature = "hooks")]
    #[test]
    fn test_anonymous_and_readonly_principals_do_not_drain_pending_injections_and_errors_skip_post_tool_use() {
        use engram::auth::{PermissionSet, TokenClaims, TransportPrincipal, UserId};
        use engram::storage::pending_injections;
        use engram::storage::queries::{create_memory, get_policy_record};
        use std::collections::HashMap;

        let mut handler = test_handler();
        handler.enable_hooks();

        let mem_id = handler
            .storage
            .with_connection(|conn| {
                pending_injections::enqueue(
                    conn,
                    "default",
                    r#"{"source_session_id":"s-anon","ended_at":"2026-01-01T00:00:00Z","notes":"keep safe","notes_truncated":false}"#,
                    Some("s-anon"),
                    None,
                )?;
                let mem = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: "policy probe".to_string(),
                        memory_type: MemoryType::Note,
                        tags: vec![],
                        metadata: HashMap::new(),
                        importance: None,
                        scope: Default::default(),
                        workspace: Some("default".to_string()),
                        tier: Default::default(),
                        defer_embedding: true,
                        ttl_seconds: None,
                        dedup_mode: Default::default(),
                        dedup_threshold: None,
                        event_time: None,
                        event_duration_seconds: None,
                        trigger_pattern: None,
                        summary_of_id: None,
                        media_url: None,
                    },
                )?;
                Ok(mem.id)
            })
            .unwrap();

        let init_req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(1)),
            method: methods::INITIALIZE.to_string(),
            params: json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "workspace": "default",
                "session_id": "s-anon-next"
            }),
        };

        let anon = TransportPrincipal::anonymous_loopback();
        let resp = handler.handle_request_as(init_req.clone(), Some(anon));
        let result = resp.result.expect("initialize must still succeed with HTTP 200");
        assert!(
            result.get("pending_injections").is_none(),
            "AnonymousLoopback initialize must not drain pending_injections"
        );
        assert_eq!(
            result
                .pointer("/capabilities/resources/subscribe")
                .and_then(|v| v.as_bool()),
            Some(true),
            "2025-11-25 initialize must advertise resources.subscribe = true"
        );

        let readonly = TransportPrincipal::from_token_claims(TokenClaims {
            user_id: UserId::from_string("reader"),
            key_id: "key-ro".to_string(),
            permissions: PermissionSet::read_only(),
            namespace: Some("default".to_string()),
            issued_at: chrono::Utc::now(),
            expires_at: None,
        })
        .unwrap();
        let ro_resp = handler.handle_request_as(init_req.clone(), Some(readonly));
        assert!(
            ro_resp
                .result
                .expect("read-only initialize must succeed")
                .get("pending_injections")
                .is_none(),
            "read-only token initialize must not drain pending_injections"
        );

        let remaining = handler
            .storage
            .with_connection(|conn| pending_injections::pending_count(conn, "default"))
            .unwrap();
        assert_eq!(remaining, 1, "pending injection must remain queued");

        // Failed tool call must not fire PostToolUse reinforcement.
        let bad_call = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(2)),
            method: methods::CALL_TOOL.to_string(),
            params: json!({
                "name": "nonexistent_tool",
                "arguments": {
                    "id": mem_id,
                    "workspace": "default"
                }
            }),
        };
        let _ = handler.handle_request_as(bad_call, None);

        // A successful read must not drain the queue or reinforce a memory
        // when a local caller restricts its own permission mode.
        for key in ["_permission_mode", "permission_mode"] {
            let mut init = init_req.clone();
            init.params[key] = json!("read_only");
            let result = handler.handle_request_as(init, None).result.unwrap();
            assert!(result.get("pending_injections").is_none(), "{key}");

            let mut arguments = json!({"ids": [mem_id], "workspace": "default"});
            arguments[key] = json!("read_only");
            let response = handler.handle_request_as(
                McpRequest {
                    jsonrpc: "2.0".to_string(),
                    id: Some(json!(3)),
                    method: methods::CALL_TOOL.to_string(),
                    params: json!({"name": "memory_expand", "arguments": arguments}),
                },
                None,
            );
            let result = response.result.unwrap();
            assert_ne!(result["isError"], true, "{key}: {result}");
        }
        let remaining = handler
            .storage
            .with_connection(|conn| pending_injections::pending_count(conn, "default"))
            .unwrap();
        assert_eq!(remaining, 1, "read-only mode must leave the injection queued");

        let policy = handler
            .storage
            .with_connection(|conn| get_policy_record(conn, mem_id))
            .unwrap()
            .expect("policy record");
        assert_eq!(policy.reinforcement_count, 0);
    }

    #[test]
    fn test_with_realtime_wires_handler_context_and_publishes_events() {
        let manager = RealtimeManager::new();
        let handler = test_handler().with_realtime(manager.clone());
        assert!(handler.make_context().realtime.is_some());

        let created = handler.handle_tool_call(
            "memory_create",
            json!({
                "content": "realtime broadcast check",
                "memory_type": "note",
                "workspace": "default"
            }),
            None,
            None,
        );
        assert!(created.get("error").is_none(), "memory_create failed: {created}");
        assert!(
            !manager.get_events_after(0).is_empty(),
            "memory_create should broadcast a realtime event when with_realtime is wired"
        );
    }

    #[test]
    fn test_hnsw_mutation_gate_wait_quiescent_returns_bool_and_separates_rxwr_from_rxhnsw() {
        let gate = HnswMutationGate::new();
        assert!(
            gate.wait_quiescent(std::time::Duration::from_millis(5)),
            "idle gate must report quiescent"
        );

        let permit = gate.enter();
        assert!(
            !gate.wait_quiescent(std::time::Duration::from_millis(15)),
            "busy gate must report false on timeout"
        );
        drop(permit);
        assert!(
            gate.wait_quiescent(std::time::Duration::from_millis(5)),
            "gate must report true once last permit drops"
        );

        // R_xwr: live local writer -> skip checkpoint AND retain lock
        assert_eq!(finalize_hnsw_and_lock_decision(true, true, true), (false, true));
        assert_eq!(finalize_hnsw_and_lock_decision(true, false, false), (false, true));
        // R_xhnsw: no live writer, HNSW disabled (default) -> skip checkpoint, RELEASE lock
        assert_eq!(finalize_hnsw_and_lock_decision(false, false, false), (false, false));
        // R_xhnsw: no live writer, HNSW enabled + quiescent -> run checkpoint, RELEASE lock
        assert_eq!(finalize_hnsw_and_lock_decision(false, true, true), (true, false));
        // R_xhnsw: no live writer, HNSW enabled + not quiescent -> skip checkpoint, RELEASE lock
        assert_eq!(finalize_hnsw_and_lock_decision(false, true, false), (false, false));
    }

    #[test]
    fn test_args_debug_redacts_all_secret_fields() {
        let args = Args::parse_from([
            "engram-server",
            "--openai-key",
            "sk-debug-secret-1",
            "--ws-auth-key",
            "ws-debug-secret-2",
            "--http-api-key",
            "http-debug-secret-3",
        ]);
        let dbg = format!("{args:?}");
        for secret in ["sk-debug-secret-1", "ws-debug-secret-2", "http-debug-secret-3"] {
            assert!(
                !dbg.contains(secret),
                "Args Debug leaked secret {secret}: {dbg}"
            );
        }
        assert!(dbg.contains("[REDACTED]"));
    }
}
