use serde_json::{json, Value};

use super::HandlerContext;

// ── Hex key parsing helper ────────────────────────────────────────────────────

/// Parse a hex-encoded 32-byte key string into a fixed-size array.
fn parse_hex_key(hex_str: &str) -> std::result::Result<[u8; 32], String> {
    if hex_str.len() != 64 {
        return Err(format!(
            "Key must be 64 hex characters (32 bytes), got {}",
            hex_str.len()
        ));
    }
    // `hex::decode` rejects non-ASCII and sign chars without byte-slicing the
    // input (a 64-byte string may contain multibyte chars).
    let bytes = hex::decode(hex_str).map_err(|e| format!("Invalid hex: {}", e))?;
    if bytes.len() != 32 {
        return Err(format!("Key must be 32 bytes, got {}", bytes.len()));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(key)
}

// ── Path validation ───────────────────────────────────────────────────────────

pub(crate) use super::path_confinement::{
    effective_snapshots_base_dir, validate_snapshot_path_with_base,
};

/// Validate a snapshot path against traversal, final symlinks, and boundary constraints
/// using `ENGRAM_SNAPSHOTS_DIR` when configured.
#[cfg(test)]
pub(crate) fn validate_snapshot_path(path: &str) -> Result<std::path::PathBuf, String> {
    let base_dir = crate::snapshot::fs_safe::configured_snapshots_base_dir();
    validate_snapshot_path_with_base(path, base_dir.as_deref())
}

/// Strictly parse an optional 32-byte hex key parameter.
///
/// Only an omitted parameter (`None`) returns `Ok(None)`; any supplied value —
/// including explicit JSON `null`, wrong types, or malformed hex strings —
/// returns an explicit error instead of silently disabling encryption, signing,
/// decryption, or signature verification.
fn parse_optional_hex_key(
    params: &Value,
    field_name: &str,
) -> std::result::Result<Option<[u8; 32]>, Value> {
    match params.get(field_name) {
        None => Ok(None),
        Some(Value::String(hex)) => parse_hex_key(hex)
            .map(Some)
            .map_err(|e| json!({"error": format!("Invalid {field_name}: {e}")})),
        Some(_) => Err(json!({
            "error": format!("Invalid {field_name}: expected a 64-character hexadecimal string")
        })),
    }
}

// ── snapshot_create ───────────────────────────────────────────────────────────

/// Create a .egm snapshot archive from the current storage.
///
/// Accepts workspace/tag/importance/type filters and optional encryption or
/// signing. Returns the snapshot manifest as JSON.
pub fn snapshot_create(ctx: &HandlerContext, params: Value) -> Value {
    use crate::snapshot::SnapshotBuilder;

    let output_path = match params.get("output_path").and_then(|v| v.as_str()) {
        Some(p) => p.to_string(),
        None => return json!({"error": "output_path is required"}),
    };

    let base_dir = match effective_snapshots_base_dir(ctx, true) {
        Ok(dir) => dir,
        Err(e) => return json!({"error": e}),
    };
    let raw_output_path = std::path::Path::new(&output_path);
    let effective_output_path =
        match validate_snapshot_path_with_base(&output_path, base_dir.as_deref()) {
            Ok(p) => p,
            Err(e) => return json!({"error": format!("Invalid output_path: {}", e)}),
        };
    if let Err(e) = ctx
        .storage
        .refuse_active_sqlite_artifact(&effective_output_path)
    {
        return json!({"error": e.to_string()});
    }

    // Resolve and authorize effective workspace before exporting.
    let workspace = match crate::mcp::permission::authorize_effective_workspace(
        "snapshot_create",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => ws,
        Err(denial) => return denial,
    };

    // Build the snapshot builder with optional filters
    let mut builder = SnapshotBuilder::new(ctx.storage.clone());

    if let Some(ws) = workspace.as_deref() {
        builder = builder.workspace(ws);
    }

    if let Some(tags_arr) = params.get("tags").and_then(|v| v.as_array()) {
        let tags: Vec<String> = tags_arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        if !tags.is_empty() {
            builder = builder.tags(tags);
        }
    }

    if let Some(min_imp) = params.get("importance_min").and_then(|v| v.as_f64()) {
        builder = builder.importance_min(min_imp as f32);
    }

    if let Some(types_arr) = params.get("memory_types").and_then(|v| v.as_array()) {
        let types: Vec<String> = types_arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        if !types.is_empty() {
            builder = builder.memory_types(types);
        }
    }

    if let Some(desc) = params.get("description").and_then(|v| v.as_str()) {
        builder = builder.description(desc);
    }

    if let Some(creator) = params.get("creator").and_then(|v| v.as_str()) {
        builder = builder.creator(creator);
    }

    // Parse optional keys strictly: non-string values are rejected instead of silently dropped.
    let encrypt_key = match parse_optional_hex_key(&params, "encrypt_key") {
        Ok(key) => key,
        Err(err_json) => return err_json,
    };
    let sign_key = match parse_optional_hex_key(&params, "sign_key") {
        Ok(key) => key,
        Err(err_json) => return err_json,
    };

    let manifest_result = match (encrypt_key.as_ref(), sign_key.as_ref()) {
        (Some(enc), Some(sig)) => builder.build_encrypted_and_signed_confined(
            raw_output_path,
            base_dir.as_deref(),
            enc,
            sig,
        ),
        (Some(enc), None) => {
            builder.build_encrypted_confined(raw_output_path, base_dir.as_deref(), enc)
        }
        (None, Some(sig)) => {
            builder.build_signed_confined(raw_output_path, base_dir.as_deref(), sig)
        }
        (None, None) => builder.build_confined(raw_output_path, base_dir.as_deref()),
    };

    match manifest_result {
        Ok(manifest) => json!({
            "output_path": output_path,
            "format_version": manifest.format_version,
            "engram_version": manifest.engram_version,
            "schema_version": manifest.schema_version,
            "memory_count": manifest.memory_count,
            "entity_count": manifest.entity_count,
            "edge_count": manifest.edge_count,
            "encrypted": manifest.encrypted,
            "signed": manifest.signed,
            "created_at": manifest.created_at.to_rfc3339(),
            "content_hash": manifest.content_hash,
            "creator": manifest.creator,
            "description": manifest.description,
        }),
        Err(e) => json!({"error": e.to_string()}),
    }
}

// ── snapshot_load ─────────────────────────────────────────────────────────────

/// Load a .egm snapshot archive into storage.
///
/// Accepts a load strategy ("merge", "replace", "isolate", or "dry_run"),
/// an optional target workspace override, and an optional decryption key.
/// Returns a LoadResult describing what was inserted.
pub fn snapshot_load(ctx: &HandlerContext, params: Value) -> Value {
    use crate::snapshot::{LoadStrategy, SnapshotLoader};
    use std::str::FromStr;

    let path_str = match params.get("path").and_then(|v| v.as_str()) {
        Some(p) => p.to_string(),
        None => return json!({"error": "path is required"}),
    };

    let base_dir = match effective_snapshots_base_dir(ctx, false) {
        Ok(dir) => dir,
        Err(e) => return json!({"error": e}),
    };
    let raw_path = std::path::Path::new(&path_str);
    let effective_path = match validate_snapshot_path_with_base(&path_str, base_dir.as_deref()) {
        Ok(p) => p,
        Err(e) => return json!({"error": format!("Invalid path: {}", e)}),
    };
    if let Err(e) = ctx.storage.refuse_active_sqlite_artifact(&effective_path) {
        return json!({"error": e.to_string()});
    }

    let strategy_str = match params.get("strategy").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => return json!({"error": "strategy is required"}),
    };

    let strategy = match LoadStrategy::from_str(&strategy_str) {
        Ok(s) => s,
        Err(e) => return json!({"error": format!("Invalid strategy: {}", e)}),
    };

    // Defense-in-depth at handler boundary: Isolate generates a fresh derived workspace
    // name outside a restricted principal's fixed namespace, so refuse it directly.
    if strategy == LoadStrategy::Isolate {
        if let Some(p) = ctx.principal.as_ref() {
            if !crate::mcp::permission::allows_all_workspaces(p) {
                return crate::mcp::permission::workspace_claim_denied("snapshot_load", p);
            }
        }
    }

    let target_workspace = match crate::mcp::permission::authorize_effective_workspace(
        "snapshot_load",
        &params,
        ctx.principal.as_ref(),
        "target_workspace",
    ) {
        Ok(ws) => ws,
        Err(denial) => return denial,
    };

    let decrypt_key_bytes = match parse_optional_hex_key(&params, "decrypt_key") {
        Ok(key) => key,
        Err(err_json) => return err_json,
    };

    let verify_key_bytes = match parse_optional_hex_key(&params, "verify_key") {
        Ok(key) => key,
        Err(err_json) => return err_json,
    };

    let result = SnapshotLoader::load_confined_with_attestation_bytes(
        &ctx.storage,
        raw_path,
        base_dir.as_deref(),
        strategy,
        target_workspace.as_deref(),
        decrypt_key_bytes.as_ref(),
        verify_key_bytes.as_ref(),
    );

    match result {
        Ok((load_result, attested_bytes)) => {
            #[cfg(feature = "attestation")]
            if strategy != LoadStrategy::DryRun {
                use crate::attestation::AttestationChain;
                let chain = AttestationChain::new(ctx.storage.clone());
                let snapshot_name = std::path::Path::new(&path_str)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path_str.clone());
                // Attest the EXACT archive bytes read once and parsed by SnapshotLoader
                // (never reopening the pathname or re-reading the file from disk).
                match attested_bytes {
                    Some(archive_bytes) => {
                        if let Err(e) =
                            chain.log_document(&archive_bytes, &snapshot_name, None, &[], None)
                        {
                            tracing::warn!(
                                snapshot = %crate::observability::redact::opaque(&snapshot_name),
                                error = %crate::observability::redact::redacted(&e),
                                "Attestation hook (snapshot_load): failed to log document"
                            );
                        }
                    }
                    None => {
                        tracing::warn!(
                            snapshot = %crate::observability::redact::opaque(&snapshot_name),
                            "Attestation hook (snapshot_load): skipped archive exceeding 100 MiB attestation ceiling"
                        );
                    }
                }
            }
            #[cfg(not(feature = "attestation"))]
            let _ = attested_bytes;
            json!({
                "strategy": load_result.strategy.to_string(),
                "memories_loaded": load_result.memories_loaded,
                "memories_skipped": load_result.memories_skipped,
                "entities_loaded": load_result.entities_loaded,
                "edges_loaded": load_result.edges_loaded,
                "target_workspace": load_result.target_workspace,
                "snapshot_origin": load_result.snapshot_origin,
            })
        }
        Err(e) => json!({"error": e.to_string()}),
    }
}

// ── snapshot_inspect ──────────────────────────────────────────────────────────

/// Inspect a .egm snapshot archive and return metadata without loading.
///
/// Returns manifest information, file list, and file size.
pub fn snapshot_inspect(ctx: &HandlerContext, params: Value) -> Value {
    use crate::snapshot::SnapshotLoader;

    let path_str = match params.get("path").and_then(|v| v.as_str()) {
        Some(p) => p.to_string(),
        None => return json!({"error": "path is required"}),
    };

    let base_dir = match effective_snapshots_base_dir(ctx, false) {
        Ok(dir) => dir,
        Err(e) => return json!({"error": e}),
    };
    let raw_path = std::path::Path::new(&path_str);
    let effective_path = match validate_snapshot_path_with_base(&path_str, base_dir.as_deref()) {
        Ok(p) => p,
        Err(e) => return json!({"error": format!("Invalid path: {}", e)}),
    };
    if let Err(e) = ctx.storage.refuse_active_sqlite_artifact(&effective_path) {
        return json!({"error": e.to_string()});
    }

    match SnapshotLoader::inspect_confined(Some(&ctx.storage), raw_path, base_dir.as_deref()) {
        Ok(info) => {
            let manifest = &info.manifest;
            json!({
                "file_size_bytes": info.file_size_bytes,
                "files": info.files,
                "manifest": {
                    "format_version": manifest.format_version,
                    "engram_version": manifest.engram_version,
                    "min_engram_version": manifest.min_engram_version,
                    "schema_version": manifest.schema_version,
                    "creator": manifest.creator,
                    "description": manifest.description,
                    "created_at": manifest.created_at.to_rfc3339(),
                    "content_hash": manifest.content_hash,
                    "memory_count": manifest.memory_count,
                    "entity_count": manifest.entity_count,
                    "edge_count": manifest.edge_count,
                    "embedding_model": manifest.embedding_model,
                    "embedding_dimensions": manifest.embedding_dimensions,
                    "encrypted": manifest.encrypted,
                    "signed": manifest.signed,
                }
            })
        }
        Err(e) => json!({"error": e.to_string()}),
    }
}

#[cfg(test)]
mod tests {
    use super::validate_snapshot_path;
    use std::sync::Mutex;

    // Serialize env-var-mutating tests to avoid races between parallel test threads.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_validate_snapshot_path_rejects_traversal_with_base_dir() {
        let _g = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir();
        std::env::set_var("ENGRAM_SNAPSHOTS_DIR", tmp.to_str().unwrap());
        let result = validate_snapshot_path("../../../etc/passwd");
        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");
        assert!(
            result.is_err(),
            "expected rejection for path traversal outside base dir"
        );
        let msg = result.unwrap_err();
        assert!(msg.contains("outside"), "unexpected error message: {}", msg);
    }

    #[test]
    fn test_validate_snapshot_path_rejects_empty() {
        let result = validate_snapshot_path("");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("empty"));
    }

    #[test]
    fn test_validate_snapshot_path_rejects_null_bytes() {
        let result = validate_snapshot_path("foo\0bar.egm");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("null"));
    }

    #[test]
    fn test_validate_snapshot_path_accepts_valid_relative() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");
        let result = validate_snapshot_path("my_snapshot.egm");
        assert!(result.is_ok(), "expected ok, got {:?}", result);
    }

    #[test]
    fn test_validate_snapshot_path_enforces_base_dir_absolute() {
        let _g = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir();
        std::env::set_var("ENGRAM_SNAPSHOTS_DIR", tmp.to_str().unwrap());
        let result = validate_snapshot_path("/etc/passwd");
        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");
        assert!(result.is_err(), "expected rejection outside base dir");
    }

    #[test]
    fn test_validate_snapshot_path_allows_within_base_dir() {
        let _g = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir();
        std::env::set_var("ENGRAM_SNAPSHOTS_DIR", tmp.to_str().unwrap());
        let valid = tmp.join("test.egm").to_string_lossy().to_string();
        let result = validate_snapshot_path(&valid);
        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");
        assert!(
            result.is_ok(),
            "expected ok for path within base dir, got {:?}",
            result
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_confined_snapshot_rejects_dangling_and_subdir_symlinks() {
        use std::os::unix::fs::symlink;

        let _g = ENV_LOCK.lock().unwrap();
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().join("base");
        let outside = root.path().join("outside");
        std::fs::create_dir(&base).unwrap();
        std::fs::create_dir(&outside).unwrap();

        let dangling = base.join("dangling.egm");
        symlink(outside.join("escaped.egm"), &dangling).unwrap();
        let sub_link = base.join("sub");
        symlink(&outside, &sub_link).unwrap();

        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let builder = crate::snapshot::SnapshotBuilder::new(storage.clone());

        assert!(
            builder.build_confined(&dangling, Some(&base)).is_err(),
            "confined build must reject dangling final symlink"
        );
        assert!(!outside.join("escaped.egm").exists());

        assert!(
            builder
                .build_confined(&sub_link.join("nested.egm"), Some(&base))
                .is_err(),
            "confined build must reject intermediate symlinked subdirectory"
        );
        assert!(!outside.join("nested.egm").exists());

        let valid_outside = outside.join("valid.egm");
        builder.build(&valid_outside).unwrap();
        assert!(
            crate::snapshot::SnapshotLoader::inspect_confined(
                Some(&storage),
                &sub_link.join("valid.egm"),
                Some(&base),
            )
            .is_err(),
            "confined inspect must reject intermediate symlinked subdirectory"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn test_relative_confined_snapshot_path_uses_base_dir_not_cwd() {
        let _g = ENV_LOCK.lock().unwrap();
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().join("snaps");
        std::fs::create_dir_all(base.join("nested")).unwrap();
        let canon_base = std::fs::canonicalize(&base).unwrap();

        std::env::set_var("ENGRAM_SNAPSHOTS_DIR", base.to_str().unwrap());
        let validated = validate_snapshot_path("nested/demo.egm")
            .expect("relative path under ENGRAM_SNAPSHOTS_DIR");
        assert_eq!(
            validated,
            canon_base.join("nested/demo.egm"),
            "validation must interpret relative paths beneath ENGRAM_SNAPSHOTS_DIR, not CWD"
        );

        // End-to-end build, inspect, and load using the SAME relative path under
        // ENGRAM_SNAPSHOTS_DIR must target `<base>/nested/demo.egm` (never `<cwd>/...`
        // or `<base>/<base>/...`).
        let src = crate::storage::Storage::open_in_memory().unwrap();
        src.with_connection(|conn| {
            crate::storage::queries::create_memory(
                conn,
                &crate::types::CreateMemoryInput {
                    content: "confined relative memory".to_string(),
                    workspace: Some("rel_ws".to_string()),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .unwrap();
        let rel_path = std::path::Path::new("nested/demo.egm");
        crate::snapshot::SnapshotBuilder::new(src)
            .build_confined(rel_path, Some(&base))
            .expect("confined relative build");
        assert!(
            canon_base.join("nested/demo.egm").exists(),
            "archive must be created beneath ENGRAM_SNAPSHOTS_DIR"
        );
        assert!(
            !std::path::Path::new("nested/demo.egm").exists(),
            "archive must NOT be written relative to process CWD"
        );

        let info = crate::snapshot::SnapshotLoader::inspect_confined(None, rel_path, Some(&base))
            .expect("confined relative inspect");
        assert_eq!(info.manifest.memory_count, 1);

        let dst = crate::storage::Storage::open_in_memory().unwrap();
        let loaded = crate::snapshot::SnapshotLoader::load_confined(
            &dst,
            rel_path,
            Some(&base),
            crate::snapshot::LoadStrategy::Merge,
            Some("rel_ws"),
            None,
            None,
        )
        .expect("confined relative load");
        assert_eq!(loaded.memories_loaded, 1);
        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");
    }

    #[test]
    fn test_snapshot_load_handler_blocks_isolate_for_restricted_principal() {
        use parking_lot::{Mutex, RwLock};
        use std::sync::Arc;

        let _g = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("ENGRAM_SNAPSHOTS_DIR", dir.path());
        let snap_path = dir.path().join("iso.egm");

        let src = crate::storage::Storage::open_in_memory().unwrap();
        src.with_connection(|conn| {
            crate::storage::queries::create_memory(
                conn,
                &crate::types::CreateMemoryInput {
                    content: "isolate check".to_string(),
                    workspace: Some("ws_a".to_string()),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .unwrap();
        crate::snapshot::SnapshotBuilder::new(src)
            .workspace("ws_a")
            .build(&snap_path)
            .unwrap();

        let dst = crate::storage::Storage::open_in_memory().unwrap();
        let mut auth = crate::auth::AuthContext::system();
        auth.namespace = Some("ws_a".to_string());
        let ctx = super::HandlerContext {
            storage: dst,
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
            principal: Some(crate::auth::TransportPrincipal::StoredToken(auth)),
        };

        // Direct handler invocation (bypassing MCP dispatcher) must still refuse Isolate
        // for a restricted principal even when target_workspace matches its allowed namespace.
        let resp = super::snapshot_load(
            &ctx,
            serde_json::json!({
                "path": snap_path.to_string_lossy(),
                "strategy": "isolate",
                "target_workspace": "ws_a",
            }),
        );
        assert_eq!(
            resp["error"]["code"], "permission_denied",
            "direct snapshot_load handler must refuse Isolate for restricted principal: {resp}"
        );
        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");
    }

    #[test]
    fn test_snapshots_dir_preserves_whitespace_and_fails_closed_on_whitespace_only() {
        let _g = ENV_LOCK.lock().unwrap();

        // Non-empty whitespace-only ENGRAM_SNAPSHOTS_DIR must NOT trim to None
        // and silently disable confinement; it must fail closed.
        std::env::set_var("ENGRAM_SNAPSHOTS_DIR", "   ");
        assert_eq!(
            crate::snapshot::fs_safe::configured_snapshots_base_dir(),
            Some(std::path::PathBuf::from("   ")),
            "whitespace-only ENGRAM_SNAPSHOTS_DIR must stay Some and fail closed"
        );
        let ws_err = validate_snapshot_path("snap.egm")
            .expect_err("whitespace-only ENGRAM_SNAPSHOTS_DIR must fail closed");
        assert!(
            ws_err.contains("ENGRAM_SNAPSHOTS_DIR cannot be resolved"),
            "unexpected error: {ws_err}"
        );

        // Legitimate directory name containing leading and trailing spaces must
        // be preserved verbatim without trimming to a different directory.
        let root = tempfile::tempdir().expect("tempdir");
        let spaced = root.path().join(" snaps ");
        std::fs::create_dir(&spaced).expect("create spaced dir");
        std::env::set_var("ENGRAM_SNAPSHOTS_DIR", &spaced);
        let resolved = validate_snapshot_path("ok.egm")
            .expect("directory name with leading/trailing spaces must work verbatim");
        assert_eq!(
            resolved,
            std::fs::canonicalize(&spaced).unwrap().join("ok.egm")
        );

        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");
    }

    #[test]
    fn adr3_network_snapshot_requires_env_dir_and_local_stdio_confines_to_data_dir_snapshots() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::remove_var("ENGRAM_SNAPSHOTS_DIR");

        let root = tempfile::tempdir().expect("tempdir");
        let data_dir = root.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let db_path = data_dir.join("engram.db");
        let storage = crate::storage::Storage::open(crate::types::StorageConfig {
            db_path: db_path.to_string_lossy().to_string(),
            storage_mode: crate::types::StorageMode::Local,
            cloud_uri: None,
            encrypt_cloud: false,
            confidence_half_life_days: 30.0,
            auto_sync: false,
            sync_debounce_ms: 5000,
        })
        .unwrap();
        let embedder = crate::embedding::create_embedder(&Default::default()).unwrap();
        let make_ctx = |principal| crate::mcp::handlers::HandlerContext {
            storage: storage.clone(),
            embedder: embedder.clone(),
            fuzzy_engine: std::sync::Arc::new(parking_lot::Mutex::new(
                crate::search::FuzzyEngine::new(),
            )),
            search_config: crate::search::SearchConfig::default(),
            realtime: None,
            embedding_cache: std::sync::Arc::new(crate::embedding::EmbeddingCache::default()),
            search_cache: std::sync::Arc::new(crate::search::SearchResultCache::new(
                Default::default(),
            )),
            hnsw_index: std::sync::Arc::new(parking_lot::RwLock::new(
                crate::search::HnswIndex::new(crate::search::HnswConfig::new(
                    embedder.dimensions(),
                    crate::search::VectorMetric::Cosine,
                )),
            )),
            #[cfg(feature = "meilisearch")]
            meili: None,
            #[cfg(feature = "meilisearch")]
            meili_indexer: None,
            #[cfg(feature = "meilisearch")]
            meili_sync_interval: 60,
            #[cfg(feature = "langfuse")]
            langfuse_runtime: std::sync::Arc::new(tokio::runtime::Runtime::new().unwrap()),
            progress_reporter: None,
            principal,
        };

        // 1. Network caller without ENGRAM_SNAPSHOTS_DIR must fail closed.
        let net_ctx = make_ctx(Some(crate::auth::TransportPrincipal::ProcessBearer(
            crate::auth::AuthContext::system(),
        )));
        let inside_snap = data_dir.join("snapshots").join("net.egm");
        let net_res = super::snapshot_create(
            &net_ctx,
            serde_json::json!({"output_path": inside_snap.to_string_lossy()}),
        );
        assert!(
            net_res
                .get("error")
                .and_then(|v| v.as_str())
                .is_some_and(|e| e.contains("ENGRAM_SNAPSHOTS_DIR")),
            "ADR #3: network snapshot_create without ENGRAM_SNAPSHOTS_DIR must fail closed: {net_res}"
        );

        // 2. Local stdio caller on disk DB confines default paths under <data_dir>/snapshots.
        let stdio_ctx = make_ctx(None);
        let outside_snap = root.path().join("outside.egm");
        let escaped = super::snapshot_create(
            &stdio_ctx,
            serde_json::json!({"output_path": outside_snap.to_string_lossy()}),
        );
        assert!(
            escaped.get("error").is_some(),
            "ADR #3: local stdio snapshot outside <data_dir>/snapshots must be refused: {escaped}"
        );
        assert!(!outside_snap.exists());

        let allowed = super::snapshot_create(
            &stdio_ctx,
            serde_json::json!({"output_path": inside_snap.to_string_lossy()}),
        );
        assert!(
            allowed.get("error").is_none(),
            "ADR #3: local stdio snapshot inside <data_dir>/snapshots should succeed: {allowed}"
        );
        assert!(inside_snap.exists());
    }
}
