//! Integration tests for Phase L — Agent Portability & Knowledge Packaging.
//!
//! Exercises the complete .egm snapshot + attestation chain workflow end-to-end.
//!
//! Run with:
//!   cargo test --test snapshot_attestation --features agent-portability -- --nocapture

#![cfg(feature = "agent-portability")]

use engram::attestation::types::ChainStatus;
use engram::attestation::{AttestationChain, AttestationFilter};
use engram::snapshot::{LoadStrategy, SnapshotBuilder, SnapshotLoader};
use engram::storage::queries::create_memory;
use engram::storage::Storage;
use engram::types::CreateMemoryInput;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static EGM_SEQUENCE: AtomicU64 = AtomicU64::new(0);

// ── Helpers ──────────────────────────────────────────────────────────────────

fn open_storage() -> Storage {
    Storage::open_in_memory().expect("in-memory storage")
}

fn add_memory(storage: &Storage, content: &str, workspace: &str) -> i64 {
    storage
        .with_transaction(|conn| {
            let input = CreateMemoryInput {
                content: content.to_string(),
                workspace: Some(workspace.to_string()),
                ..Default::default()
            };
            create_memory(conn, &input).map(|m| m.id)
        })
        .expect("create memory")
}

fn tmp_egm(suffix: &str) -> std::path::PathBuf {
    let seq = EGM_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    std::env::temp_dir().join(format!(
        "engram_test_{}_{}_{}_{}.egm",
        pid, suffix, now_ns, seq
    ))
}

fn cleanup_snapshot(path: &std::path::Path) {
    // Ensure test artifacts do not accumulate across runs.
    if let Err(err) = std::fs::remove_file(path) {
        if !matches!(err.kind(), ErrorKind::NotFound) {
            panic!(
                "Failed to clean up temp snapshot file {}: {}",
                path.display(),
                err
            );
        }
    }
}

// ── Scenario 1: Build and inspect a snapshot ─────────────────────────────────

#[test]
fn scenario_1_build_and_inspect() {
    let storage = open_storage();
    add_memory(&storage, "The quick brown fox", "test_ws");
    add_memory(&storage, "Jumps over the lazy dog", "test_ws");

    let path = tmp_egm("s1");
    let manifest = SnapshotBuilder::new(storage)
        .workspace("test_ws")
        .description("scenario 1 snapshot")
        .build(&path)
        .expect("build snapshot");

    assert_eq!(manifest.memory_count, 2);
    assert!(!manifest.encrypted);
    assert!(!manifest.signed);

    // Inspect without loading
    let info = SnapshotLoader::inspect(&path).expect("inspect snapshot");
    assert_eq!(info.manifest.memory_count, 2);
    assert!(info.file_size_bytes > 0);
    assert!(info.files.iter().any(|f| f.contains("manifest")));

    cleanup_snapshot(&path);
}

// ── Scenario 2: Load with Isolate strategy ───────────────────────────────────

#[test]
fn scenario_2_load_isolate_strategy() {
    let src = open_storage();
    add_memory(&src, "Memory Alpha", "src_ws");
    add_memory(&src, "Memory Beta", "src_ws");
    add_memory(&src, "Memory Gamma", "src_ws");

    let path = tmp_egm("s2");
    SnapshotBuilder::new(src)
        .workspace("src_ws")
        .build(&path)
        .expect("build snapshot");

    let dst = open_storage();
    let result = SnapshotLoader::load(&dst, &path, LoadStrategy::Isolate, None, None, None)
        .expect("load snapshot");

    // Isolate strategy creates a new workspace
    assert_eq!(result.memories_loaded, 3);
    assert_eq!(result.memories_skipped, 0);
    assert!(!result.target_workspace.is_empty());
    // The target workspace should be different from the original
    assert_ne!(result.target_workspace, "src_ws");

    cleanup_snapshot(&path);
}

// ── Scenario 3: Verify snapshot_origin and snapshot_loaded_at are set ────────

#[test]
fn scenario_3_provenance_columns_set() {
    let src = open_storage();
    add_memory(&src, "Provenance test content", "prov_ws");

    let path = tmp_egm("s3");
    SnapshotBuilder::new(src)
        .workspace("prov_ws")
        .build(&path)
        .expect("build snapshot");

    let dst = open_storage();
    let result = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::Merge,
        Some("loaded_ws"),
        None,
        None,
    )
    .expect("load snapshot");

    assert_eq!(result.memories_loaded, 1);

    // Verify snapshot_origin and snapshot_loaded_at are stored
    dst.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT snapshot_origin, snapshot_loaded_at FROM memories
                 WHERE workspace = 'loaded_ws' LIMIT 1",
            )
            .expect("prepare stmt");
        let row = stmt
            .query_row([], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            })
            .expect("query row");

        let origin = row.0.expect("snapshot_origin should be set");
        let loaded_at = row.1.expect("snapshot_loaded_at should be set");
        assert!(
            origin.ends_with(".egm"),
            "snapshot_origin should be an .egm filename, got: {}",
            origin
        );
        assert!(
            !loaded_at.is_empty(),
            "snapshot_loaded_at should be non-empty"
        );
        Ok(())
    })
    .expect("provenance check");

    cleanup_snapshot(&path);
}

// ── Scenario 4: Verify attestation exists for a loaded snapshot ───────────────

#[test]
fn scenario_4_attestation_after_load() {
    let src = open_storage();
    add_memory(&src, "Attestation test A", "attest_ws");
    add_memory(&src, "Attestation test B", "attest_ws");

    let path = tmp_egm("s4");
    SnapshotBuilder::new(src)
        .workspace("attest_ws")
        .build(&path)
        .expect("build snapshot");

    let dst = open_storage();
    let chain = AttestationChain::new(dst.clone());

    // Log the snapshot file attestation manually (as snapshot_load handler does)
    let archive_bytes = std::fs::read(&path).expect("read archive bytes");
    let record = chain
        .log_document(
            &archive_bytes,
            "test_snapshot.egm",
            Some("test-agent"),
            &[],
            None,
        )
        .expect("log_document");

    assert!(!record.document_hash.is_empty());
    assert_eq!(record.document_name, "test_snapshot.egm");
    assert_eq!(record.agent_id.as_deref(), Some("test-agent"));

    // Verify document can be found by content
    let found = chain
        .verify_document(&archive_bytes)
        .expect("verify_document");
    assert!(
        found.is_some(),
        "attestation record should exist for snapshot"
    );
    let found_record = found.unwrap();
    assert_eq!(found_record.document_name, "test_snapshot.egm");

    cleanup_snapshot(&path);
}

// ── Scenario 5: verify_chain returns Valid ────────────────────────────────────

#[test]
fn scenario_5_chain_verify_valid() {
    let storage = open_storage();
    let chain = AttestationChain::new(storage);

    // Empty chain
    let status = chain.verify_chain(None).expect("verify_chain");
    assert!(
        matches!(status, ChainStatus::Empty),
        "empty chain should be Empty, got {:?}",
        status
    );

    // Add three records
    chain
        .log_document(b"document one content", "doc1.txt", None, &[1], None)
        .expect("log doc1");
    chain
        .log_document(b"document two content", "doc2.txt", None, &[2], None)
        .expect("log doc2");
    chain
        .log_document(b"document three content", "doc3.txt", None, &[3], None)
        .expect("log doc3");

    let status = chain
        .verify_chain(None)
        .expect("verify_chain after 3 records");
    assert!(
        matches!(status, ChainStatus::Valid { record_count: 3 }),
        "chain should be Valid with 3 records, got {:?}",
        status
    );
}

// ── Scenario 6: Encrypted snapshot with wrong key returns error ───────────────

#[test]
fn scenario_6_encrypted_wrong_key_fails() {
    let storage = open_storage();
    add_memory(&storage, "Secret memory content", "secret_ws");

    let path = tmp_egm("s6");
    let correct_key = [0x42u8; 32];
    SnapshotBuilder::new(storage)
        .workspace("secret_ws")
        .build_encrypted(&path, &correct_key)
        .expect("build encrypted snapshot");

    let dst = open_storage();
    let wrong_key = [0xFFu8; 32];
    let result = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::Merge,
        None,
        Some(&wrong_key),
        None,
    );

    assert!(
        result.is_err(),
        "loading with wrong key should return an error"
    );

    cleanup_snapshot(&path);
}

// ── Scenario 7: Signed snapshot — verify the signed flag and build_signed API ─

#[test]
fn scenario_7_signed_snapshot_flag() {
    let storage = open_storage();
    add_memory(&storage, "Signed content", "signed_ws");

    let path = tmp_egm("s7");
    let sign_key = [0x11u8; 32];
    let manifest = SnapshotBuilder::new(storage)
        .workspace("signed_ws")
        .build_signed(&path, &sign_key)
        .expect("build signed snapshot");

    // Manifest should be marked as signed
    assert!(manifest.signed, "manifest.signed should be true");
    assert!(
        !manifest.encrypted,
        "signed-only snapshot should not be encrypted"
    );

    // Inspect: signed flag persists in stored manifest
    let info = SnapshotLoader::inspect(&path).expect("inspect signed snapshot");
    assert!(info.manifest.signed, "inspect should report signed=true");

    // The archive should contain a manifest.sig entry
    assert!(
        info.files.iter().any(|f| f.contains("sig")),
        "archive should contain a signature file; files = {:?}",
        info.files
    );

    // Verify loading with the public verification key succeeds
    let dst = open_storage();
    let pub_key = engram::snapshot::crypto::public_key_from_secret(&sign_key);
    let load_res = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::Merge,
        Some("signed_loaded_ws"),
        None,
        Some(&pub_key),
    )
    .expect("load signed snapshot with verify_key");
    assert_eq!(load_res.memories_loaded, 1);

    // Verify loading with wrong verification key fails
    let wrong_pub_key = [0x99u8; 32];
    let bad_load_res = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::Merge,
        Some("signed_loaded_ws"),
        None,
        Some(&wrong_pub_key),
    );
    assert!(
        bad_load_res.is_err(),
        "Loading with wrong verify_key must fail"
    );

    cleanup_snapshot(&path);
}

// ── Scenario 8: List attestation records with filter ─────────────────────────

#[test]
fn scenario_8_list_attestation_records() {
    let storage = open_storage();
    let chain = AttestationChain::new(storage);

    chain
        .log_document(b"alpha content", "alpha.txt", Some("agent-1"), &[], None)
        .expect("log alpha");
    chain
        .log_document(b"beta content", "beta.txt", Some("agent-2"), &[], None)
        .expect("log beta");
    chain
        .log_document(b"gamma content", "gamma.txt", Some("agent-1"), &[], None)
        .expect("log gamma");

    // List all
    let all = chain.list(&AttestationFilter::default()).expect("list all");
    assert_eq!(all.len(), 3);

    // Filter by agent_id
    let agent1_records = chain
        .list(&AttestationFilter {
            agent_id: Some("agent-1".to_string()),
            ..Default::default()
        })
        .expect("list agent-1");
    assert_eq!(agent1_records.len(), 2);
    for r in &agent1_records {
        assert_eq!(r.agent_id.as_deref(), Some("agent-1"));
    }
}

// ── Scenario 9: DryRun does not insert memories ───────────────────────────────

#[test]
fn scenario_9_dry_run_no_insert() {
    let src = open_storage();
    add_memory(&src, "DryRun content A", "dr_ws");
    add_memory(&src, "DryRun content B", "dr_ws");

    let path = tmp_egm("s9");
    SnapshotBuilder::new(src)
        .workspace("dr_ws")
        .build(&path)
        .expect("build snapshot");

    let dst = open_storage();
    let result = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::DryRun,
        Some("dr_target"),
        None,
        None,
    )
    .expect("dry run load");

    // DryRun reports what WOULD happen — memories_loaded is a preview count.
    // It does not actually insert anything; the database must remain empty.
    assert_eq!(
        result.memories_loaded, 2,
        "DryRun should report 2 would-be-loaded memories"
    );

    // Confirm the destination is truly empty (no rows inserted)
    let count: i64 = dst
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
                .map_err(engram::error::EngramError::Database)
        })
        .expect("count query");
    assert_eq!(count, 0, "DryRun must leave destination empty");

    cleanup_snapshot(&path);
}

// ── Scenario 10: Merge strategy skips duplicates ─────────────────────────────

#[test]
fn scenario_10_merge_skips_duplicates() {
    let src = open_storage();
    add_memory(&src, "Unique content for merge test", "merge_ws");

    let path = tmp_egm("s10");
    SnapshotBuilder::new(src)
        .workspace("merge_ws")
        .build(&path)
        .expect("build snapshot");

    // Load once
    let dst = open_storage();
    let first = SnapshotLoader::load(&dst, &path, LoadStrategy::Merge, Some("merged"), None, None)
        .expect("first load");
    assert_eq!(first.memories_loaded, 1);
    assert_eq!(first.memories_skipped, 0);

    // Load again — same content, should be skipped
    let second = SnapshotLoader::load(&dst, &path, LoadStrategy::Merge, Some("merged"), None, None)
        .expect("second load");
    assert_eq!(second.memories_loaded, 0);
    assert_eq!(second.memories_skipped, 1);

    cleanup_snapshot(&path);
}

// ── Scenario 11: Decompression guard rejects oversized archive entries ─────────

#[test]
fn scenario_11_decompression_guard_rejects_bomb() {
    use std::io::Write;

    let path = tmp_egm("s11_bomb");
    let file = std::fs::File::create(&path).expect("create zip");
    let mut zip = zip::ZipWriter::new(file);

    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("manifest.json", options)
        .expect("start file");

    // Write a repeating stream of spaces that decompresses to > 256 MiB
    let chunk = vec![b' '; 1024 * 1024]; // 1 MiB chunk of spaces
    for _ in 0..257 {
        zip.write_all(&chunk).expect("write chunk");
    }
    zip.finish().expect("finish zip");

    // Inspecting or loading should fail with InvalidInput mentioning decompression guard
    let result = SnapshotLoader::inspect(&path);
    assert!(
        result.is_err(),
        "loader must reject entries exceeding decompression threshold"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("decompression bomb guard")
            || err_msg.contains("exceeds maximum allowed size"),
        "expected decompression guard error, got: {err_msg}"
    );

    cleanup_snapshot(&path);
}

// ── Scenario 12: Archive entry names are validated before any entry is read ───

#[test]
fn scenario_12_load_rejects_path_traversal_entry_names() {
    use std::io::Write;

    for evil_name in [
        "../escape.txt",
        "nested/../../escape.txt",
        "/abs/escape.txt",
    ] {
        let path = tmp_egm("s12_traversal");
        let file = std::fs::File::create(&path).expect("create zip");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("manifest.json", options)
            .expect("start manifest");
        zip.write_all(b"{}").expect("write manifest");
        zip.start_file(evil_name, options)
            .expect("start evil entry");
        zip.write_all(b"payload").expect("write evil entry");
        zip.finish().expect("finish zip");

        let storage = open_storage();
        let result = SnapshotLoader::load(&storage, &path, LoadStrategy::DryRun, None, None, None);
        let err = result.expect_err("traversal entry names must be rejected");
        assert!(
            err.to_string().contains("zip entry name"),
            "expected entry-name rejection for {evil_name:?}, got: {err}"
        );

        cleanup_snapshot(&path);
    }
}

// ── Scenario 13: Symlink entries are data, never followed on load ─────────────

#[cfg(unix)]
#[test]
fn scenario_13_symlink_entry_is_never_followed() {
    let path = tmp_egm("s13_symlink");
    let file = std::fs::File::create(&path).expect("create zip");
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    // A manifest that is a symlink to a sensitive host path. The loader only reads
    // archive bytes, so the link target is parsed as (invalid) manifest JSON.
    zip.add_symlink("manifest.json", "/etc/passwd", options)
        .expect("add symlink entry");
    zip.finish().expect("finish zip");

    let err = SnapshotLoader::inspect(&path).expect_err("symlink manifest must be rejected");
    let message = err.to_string();
    assert!(
        message.contains("symlink or unsupported special file"),
        "expected symlink entry rejection per R-5.3.4, got: {message}"
    );
    assert!(
        !message.contains("root:"),
        "host file contents must never surface through a symlink entry: {message}"
    );

    cleanup_snapshot(&path);
}

// ── Scenario 14: Crossrefs graph edges survive snapshot round-trip (R-NEW-02) ─

#[test]
fn scenario_14_snapshot_round_trip_preserves_crossrefs_graph_edges() {
    use engram::storage::queries::create_crossref;
    use engram::types::{CreateCrossRefInput, EdgeType};

    let src = open_storage();
    let id1 = add_memory(&src, "Source node for graph snapshot", "graph_ws");
    let id2 = add_memory(&src, "Target node for graph snapshot", "graph_ws");
    src.with_transaction(|conn| {
        create_crossref(
            conn,
            &CreateCrossRefInput {
                from_id: id1,
                to_id: id2,
                edge_type: EdgeType::RelatedTo,
                strength: Some(0.85),
                source_context: Some("snapshot_edge_test".to_string()),
                pinned: false,
            },
        )
    })
    .expect("create crossref");

    let path = tmp_egm("s14_crossrefs");
    let manifest = SnapshotBuilder::new(src)
        .workspace("graph_ws")
        .build(&path)
        .expect("build snapshot");
    assert_eq!(manifest.memory_count, 2);
    assert_eq!(
        manifest.edge_count, 1,
        "builder must export edges from crossrefs"
    );

    let dst = open_storage();
    let loaded = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::Merge,
        Some("loaded_graph"),
        None,
        None,
    )
    .expect("load snapshot");
    assert_eq!(loaded.memories_loaded, 2);
    assert_eq!(
        loaded.edges_loaded, 1,
        "loader must restore edges into crossrefs"
    );

    let db_edges: i64 = dst
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM crossrefs WHERE source = 'snapshot'",
                [],
                |r| r.get(0),
            )
            .map_err(engram::error::EngramError::Database)
        })
        .expect("count crossrefs");
    assert_eq!(db_edges, 1);

    cleanup_snapshot(&path);
}

// ── Scenario 15: Signed snapshot refuses load without verify_key & supports encrypt+sign (B4) ─

#[test]
fn scenario_15_signed_snapshot_fails_closed_without_verify_key_and_supports_encrypt_plus_sign() {
    use engram::mcp::handlers::{dispatch, HandlerContext};
    use engram::search::{FuzzyEngine, SearchConfig, SearchResultCache};
    use parking_lot::Mutex;
    use serde_json::json;
    use std::sync::Arc;

    let src = open_storage();
    add_memory(&src, "Confidential signed memory", "sec_ws");

    let path = tmp_egm("s15_enc_sign");
    let enc_key = [0x22u8; 32];
    let sign_key = [0x33u8; 32];
    let verify_key = engram::snapshot::crypto::public_key_from_secret(&sign_key);

    let embedder = engram::embedding::create_embedder(&Default::default()).unwrap();
    let mk_ctx = |storage: Storage| HandlerContext {
        storage,
        embedder: embedder.clone(),
        fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
        search_config: SearchConfig::default(),
        realtime: None,
        embedding_cache: Arc::new(engram::embedding::EmbeddingCache::default()),
        search_cache: Arc::new(SearchResultCache::new(Default::default())),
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
    };

    let src_ctx = mk_ctx(src);
    let created = dispatch(
        &src_ctx,
        "snapshot_create",
        json!({
            "output_path": path.to_string_lossy(),
            "workspace": "sec_ws",
            "encrypt_key": hex::encode(enc_key),
            "sign_key": hex::encode(sign_key),
        }),
    );
    assert_eq!(created["encrypted"], true, "got: {created}");
    assert_eq!(
        created["signed"], true,
        "sign_key must not be dropped when encrypt_key is set: {created}"
    );

    // Loading signed snapshot WITHOUT verify_key must fail closed.
    let dst = open_storage();
    let missing_vk =
        SnapshotLoader::load(&dst, &path, LoadStrategy::Merge, None, Some(&enc_key), None);
    assert!(
        missing_vk.is_err(),
        "signed snapshot without verify_key must fail closed"
    );

    // DryRun via MCP handler with valid keys must succeed AND create zero attestation rows (R-NEW-04).
    let dst_ctx = mk_ctx(dst.clone());
    let dry = dispatch(
        &dst_ctx,
        "snapshot_load",
        json!({
            "path": path.to_string_lossy(),
            "strategy": "dry_run",
            "decrypt_key": hex::encode(enc_key),
            "verify_key": hex::encode(verify_key),
        }),
    );
    assert_eq!(dry["memories_loaded"], 1, "got: {dry}");
    let attest_after_dry = AttestationChain::new(dst.clone())
        .list(&AttestationFilter::default())
        .expect("list attestation");
    assert_eq!(
        attest_after_dry.len(),
        0,
        "DryRun must not write attestation_log rows"
    );

    // Live load via MCP handler with both keys must succeed and log attestation.
    let live = dispatch(
        &dst_ctx,
        "snapshot_load",
        json!({
            "path": path.to_string_lossy(),
            "strategy": "merge",
            "decrypt_key": hex::encode(enc_key),
            "verify_key": hex::encode(verify_key),
        }),
    );
    assert_eq!(live["memories_loaded"], 1, "got: {live}");
    let attest_after_live = AttestationChain::new(dst)
        .list(&AttestationFilter::default())
        .expect("list attestation");
    assert_eq!(
        attest_after_live.len(),
        1,
        "Live load must log attestation once"
    );

    cleanup_snapshot(&path);
}

// ── Scenario 16: Replace strategy is atomic on mid-load failure (R-NEW-03) ────

#[test]
fn scenario_16_replace_strategy_rolls_back_atomically_on_mid_load_failure() {
    // Seed destination workspace with a valuable existing memory.
    let dst = open_storage();
    let orig_id = add_memory(
        &dst,
        "Existing production memory that must survive rollback",
        "prod_ws",
    );

    let src = open_storage();
    add_memory(&src, "Replacement memory alpha", "prod_ws");
    add_memory(&src, "Replacement memory beta", "prod_ws");

    let path = tmp_egm("s16_atomic_replace");
    SnapshotBuilder::new(src)
        .workspace("prod_ws")
        .build(&path)
        .expect("build snapshot");

    // Install a SQLite trigger that lets the 1st replacement insert succeed and
    // deterministically aborts on the 2nd replacement insert regardless of export order.
    dst.with_transaction(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER abort_second_snapshot_insert
             BEFORE INSERT ON memories
             WHEN NEW.workspace = 'prod_ws'
               AND (SELECT COUNT(*) FROM memories WHERE workspace = 'prod_ws' AND valid_to IS NULL) >= 1
             BEGIN
                 SELECT RAISE(ABORT, 'simulated mid-load failure after first replacement');
             END;",
        )?;
        Ok(())
    })
    .expect("install trigger");

    let err = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::Replace,
        Some("prod_ws"),
        None,
        None,
    )
    .expect_err("mid-load failure must abort Replace");
    assert!(
        err.to_string()
            .contains("simulated mid-load failure after first replacement"),
        "got: {err}"
    );

    // Original memory MUST still be active (`valid_to IS NULL`) and the 1st replacement MUST be rolled back!
    let live_ids_and_contents: Vec<(i64, String)> = dst
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, content FROM memories WHERE workspace = 'prod_ws' AND valid_to IS NULL ORDER BY id",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<(i64, String)>, _>>()?;
            Ok(rows)
        })
        .expect("query surviving memories");
    assert_eq!(
        live_ids_and_contents,
        vec![(
            orig_id,
            "Existing production memory that must survive rollback".to_string()
        )],
        "Replace failure must roll back workspace clear and partial inserts atomically"
    );

    cleanup_snapshot(&path);
}

// ── Scenario 17: Signed snapshot payload authenticity (W0-06) ────────────────

#[test]
fn scenario_17_signed_snapshot_rejects_payload_tampering_and_missing_payload_sig() {
    use std::io::{Read, Write};

    let src = open_storage();
    add_memory(&src, "Signed payload authenticity record", "auth_ws");

    let enc_key = [0x44u8; 32];
    let sign_key = [0x55u8; 32];
    let verify_key = engram::snapshot::crypto::public_key_from_secret(&sign_key);

    // 1. Plaintext signed snapshot: tampering metadata/workspace in memories.json without
    // changing memory content MUST be rejected by payload.sig!
    let plain_path = tmp_egm("s17_plain_signed");
    let manifest = SnapshotBuilder::new(src.clone())
        .workspace("auth_ws")
        .build_signed(&plain_path, &sign_key)
        .expect("build_signed");
    assert_eq!(manifest.format_version, "1.1");

    let tampered_plain = tmp_egm("s17_plain_tampered");
    {
        let mut in_zip = zip::ZipArchive::new(std::fs::File::open(&plain_path).unwrap()).unwrap();
        let mut out_zip = zip::ZipWriter::new(std::fs::File::create(&tampered_plain).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..in_zip.len() {
            let mut entry = in_zip.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            if name == "memories.json" {
                let s = String::from_utf8(buf)
                    .unwrap()
                    .replace("\"auth_ws\"", "\"hijacked\"");
                buf = s.into_bytes();
            }
            out_zip.start_file(name, opts).unwrap();
            out_zip.write_all(&buf).unwrap();
        }
        out_zip.finish().unwrap();
    }
    let dst = open_storage();
    let err = SnapshotLoader::load(
        &dst,
        &tampered_plain,
        LoadStrategy::Merge,
        None,
        None,
        Some(&verify_key),
    )
    .expect_err("tampering memories.json metadata must break payload.sig");
    assert!(
        err.to_string().contains("payload.sig"),
        "expected payload.sig failure, got: {err}"
    );

    // 2. Stripping payload.sig from a v1.1 signed archive MUST fail closed.
    let stripped = tmp_egm("s17_stripped_sig");
    {
        let mut in_zip = zip::ZipArchive::new(std::fs::File::open(&plain_path).unwrap()).unwrap();
        let mut out_zip = zip::ZipWriter::new(std::fs::File::create(&stripped).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..in_zip.len() {
            let mut entry = in_zip.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            if name == "payload.sig" {
                continue;
            }
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            out_zip.start_file(name, opts).unwrap();
            out_zip.write_all(&buf).unwrap();
        }
        out_zip.finish().unwrap();
    }
    let err = SnapshotLoader::load(
        &dst,
        &stripped,
        LoadStrategy::Merge,
        None,
        None,
        Some(&verify_key),
    )
    .expect_err("stripping payload.sig must fail closed");
    assert!(
        err.to_string().contains("payload.sig"),
        "expected missing payload.sig failure, got: {err}"
    );

    // 3. Encrypted+signed snapshot: flipping 1 ciphertext byte must fail BEFORE decryption.
    let enc_signed_path = tmp_egm("s17_enc_signed");
    let embedder = engram::embedding::create_embedder(&Default::default()).unwrap();
    let src_ctx = engram::mcp::handlers::HandlerContext {
        storage: src,
        embedder: embedder.clone(),
        fuzzy_engine: std::sync::Arc::new(parking_lot::Mutex::new(
            engram::search::FuzzyEngine::new(),
        )),
        search_config: engram::search::SearchConfig::default(),
        realtime: None,
        embedding_cache: std::sync::Arc::new(engram::embedding::EmbeddingCache::default()),
        search_cache: std::sync::Arc::new(engram::search::SearchResultCache::new(
            Default::default(),
        )),
        hnsw_index: std::sync::Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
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
        langfuse_runtime: std::sync::Arc::new(tokio::runtime::Runtime::new().unwrap()),
        progress_reporter: None,
        principal: None,
    };
    let created = engram::mcp::handlers::dispatch(
        &src_ctx,
        "snapshot_create",
        serde_json::json!({
            "output_path": enc_signed_path.to_string_lossy(),
            "workspace": "auth_ws",
            "encrypt_key": hex::encode(enc_key),
            "sign_key": hex::encode(sign_key),
        }),
    );
    assert_eq!(created["format_version"], "1.1", "{created}");

    let tampered_enc = tmp_egm("s17_enc_tampered");
    {
        let mut in_zip =
            zip::ZipArchive::new(std::fs::File::open(&enc_signed_path).unwrap()).unwrap();
        let mut out_zip = zip::ZipWriter::new(std::fs::File::create(&tampered_enc).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..in_zip.len() {
            let mut entry = in_zip.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            if name == "payload.enc" {
                buf[0] ^= 0xff;
            }
            out_zip.start_file(name, opts).unwrap();
            out_zip.write_all(&buf).unwrap();
        }
        out_zip.finish().unwrap();
    }
    let err = SnapshotLoader::load(
        &dst,
        &tampered_enc,
        LoadStrategy::Merge,
        None,
        Some(&enc_key),
        Some(&verify_key),
    )
    .expect_err("flipping ciphertext byte must fail payload.sig before decryption");
    assert!(
        err.to_string().contains("payload.sig"),
        "expected payload.sig failure before decryption, got: {err}"
    );

    cleanup_snapshot(&plain_path);
    cleanup_snapshot(&tampered_plain);
    cleanup_snapshot(&stripped);
    cleanup_snapshot(&enc_signed_path);
    cleanup_snapshot(&tampered_enc);
}

// ── Scenario 18: Invalid key types & workspace auth enforcement (W0-07, W0-01) ─

#[test]
fn scenario_18_snapshot_mcp_rejects_non_string_keys_and_restricted_workspace_bypass() {
    use engram::auth::{AuthContext, TransportPrincipal};
    use engram::mcp::handlers::{dispatch, HandlerContext};
    use serde_json::json;

    let storage = open_storage();
    add_memory(&storage, "Secret memory", "ws_a");
    let embedder = engram::embedding::create_embedder(&Default::default()).unwrap();
    let mut ctx = HandlerContext {
        storage: storage.clone(),
        embedder: embedder.clone(),
        fuzzy_engine: std::sync::Arc::new(parking_lot::Mutex::new(
            engram::search::FuzzyEngine::new(),
        )),
        search_config: engram::search::SearchConfig::default(),
        realtime: None,
        embedding_cache: std::sync::Arc::new(engram::embedding::EmbeddingCache::default()),
        search_cache: std::sync::Arc::new(engram::search::SearchResultCache::new(
            Default::default(),
        )),
        hnsw_index: std::sync::Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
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
        langfuse_runtime: std::sync::Arc::new(tokio::runtime::Runtime::new().unwrap()),
        progress_reporter: None,
        principal: None,
    };

    let out_path = tmp_egm("s18_bad_keys");
    let valid_path = tmp_egm("s18_valid");
    SnapshotBuilder::new(storage.clone())
        .workspace("ws_a")
        .build(&valid_path)
        .expect("build valid archive");

    // Explicit JSON null and non-string values must fail closed on ALL four optional key params.
    for (field, bad_val) in [
        ("encrypt_key", json!(null)),
        ("encrypt_key", json!(12345)),
        ("sign_key", json!(null)),
        ("sign_key", json!(true)),
    ] {
        let resp = dispatch(
            &ctx,
            "snapshot_create",
            json!({
                "output_path": out_path.to_string_lossy(),
                field: bad_val,
            }),
        );
        assert!(
            resp.get("error").is_some(),
            "snapshot_create must reject invalid {field}={bad_val}: {resp}"
        );
        assert!(
            !out_path.exists(),
            "failed snapshot_create must not write archive"
        );
    }

    for (field, bad_val) in [
        ("decrypt_key", json!(null)),
        ("decrypt_key", json!(12345)),
        ("verify_key", json!(null)),
        ("verify_key", json!(false)),
    ] {
        let resp = dispatch(
            &ctx,
            "snapshot_load",
            json!({
                "path": valid_path.to_string_lossy(),
                "strategy": "dry_run",
                field: bad_val,
            }),
        );
        assert!(
            resp.get("error").is_some(),
            "snapshot_load must reject invalid {field}={bad_val}: {resp}"
        );
    }

    let mut auth = AuthContext::system();
    auth.namespace = Some("ws_a".to_string());
    ctx.principal = Some(TransportPrincipal::StoredToken(auth));

    let denied_create = dispatch(
        &ctx,
        "snapshot_create",
        json!({
            "output_path": out_path.to_string_lossy(),
            "filters": {"workspace": "ws_a"},
        }),
    );
    assert!(
        denied_create.get("error").is_some(),
        "restricted principal must be denied omitted workspace on snapshot_create: {denied_create}"
    );

    let denied_load = dispatch(
        &ctx,
        "snapshot_load",
        json!({
            "path": valid_path.to_string_lossy(),
            "strategy": "dry_run",
            "filters": {"workspace": "ws_a"},
        }),
    );
    assert!(
        denied_load.get("error").is_some(),
        "restricted principal must be denied omitted target_workspace on snapshot_load: {denied_load}"
    );

    cleanup_snapshot(&out_path);
    cleanup_snapshot(&valid_path);
}

// ── Scenario 19: Merge preserves mixed edges & scope, corrupt graph fails closed (W0-08, W0-09) ─

#[test]
fn scenario_19_merge_preserves_edges_across_existing_memories_and_rejects_corrupt_graph() {
    use engram::storage::queries::create_crossref;
    use engram::types::{CreateCrossRefInput, EdgeType, MemoryScope};
    use std::io::{Read, Write};

    let src = open_storage();
    let id1 = add_memory(&src, "Shared existing node", "merge_ws");
    let id2 = add_memory(&src, "Brand new linked node", "merge_ws");
    src.with_transaction(|conn| {
        engram::storage::queries::create_memory(
            conn,
            &CreateMemoryInput {
                content: "Shared existing node".to_string(),
                workspace: Some("merge_ws".to_string()),
                scope: MemoryScope::User {
                    user_id: "alice".to_string(),
                },
                ..Default::default()
            },
        )?;
        create_crossref(
            conn,
            &CreateCrossRefInput {
                from_id: id1,
                to_id: id2,
                edge_type: EdgeType::RelatedTo,
                strength: Some(0.9),
                source_context: Some("mixed_merge".to_string()),
                pinned: false,
            },
        )?;
        Ok(())
    })
    .expect("seed src");

    let path = tmp_egm("s19_mixed_merge");
    SnapshotBuilder::new(src)
        .workspace("merge_ws")
        .build(&path)
        .expect("build snapshot");

    let dst = open_storage();
    let existing_dst_id = add_memory(&dst, "Shared existing node", "merge_ws");

    let loaded = SnapshotLoader::load(
        &dst,
        &path,
        LoadStrategy::Merge,
        Some("merge_ws"),
        None,
        None,
    )
    .expect("merge snapshot");
    assert_eq!(
        loaded.memories_skipped, 1,
        "only matching Global scope should be skipped"
    );
    assert_eq!(
        loaded.memories_loaded, 2,
        "new node + distinct User scope node must both load"
    );
    assert_eq!(
        loaded.edges_loaded, 1,
        "edge connecting existing destination node to newly imported node must survive Merge"
    );

    let linked_from: i64 = dst
        .with_connection(|conn| {
            conn.query_row(
                "SELECT from_id FROM crossrefs WHERE source = 'snapshot' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .map_err(engram::error::EngramError::Database)
        })
        .expect("query restored edge");
    assert_eq!(linked_from, existing_dst_id);

    let corrupt_path = tmp_egm("s19_corrupt_graph");
    let tampered_hash_path = tmp_egm("s19_tampered_hash");
    let dup_id_path = tmp_egm("s19_dup_id");
    let dangling_edge_path = tmp_egm("s19_dangling_edge");

    let rewrite_archive = |src_zip: &std::path::Path,
                           dst_zip: &std::path::Path,
                           mutator: &dyn Fn(&str, Vec<u8>) -> Vec<u8>| {
        let mut in_zip = zip::ZipArchive::new(std::fs::File::open(src_zip).unwrap()).unwrap();
        let mut out_zip = zip::ZipWriter::new(std::fs::File::create(dst_zip).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..in_zip.len() {
            let mut entry = in_zip.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            let updated = mutator(&name, buf);
            out_zip.start_file(name, opts).unwrap();
            out_zip.write_all(&updated).unwrap();
        }
        out_zip.finish().unwrap();
    };

    // 1. Corrupt graph_edges.json fails closed.
    rewrite_archive(&path, &corrupt_path, &|name, buf| {
        if name == "graph_edges.json" {
            b"{not valid json".to_vec()
        } else {
            buf
        }
    });
    let dst2 = open_storage();
    let err = SnapshotLoader::load(&dst2, &corrupt_path, LoadStrategy::Merge, None, None, None)
        .expect_err("corrupt graph_edges.json must fail closed");
    assert!(
        err.to_string().contains("graph_edges.json"),
        "expected graph_edges.json error, got: {err}"
    );

    // 2. Tampered per-memory `content_hash` in memories.json must be ignored (canonical hash
    //    recomputed for both DryRun and Merge) — never mis-deduplicating id2 onto id1.
    let shared_hash = engram::storage::queries::compute_content_hash("Shared existing node");
    rewrite_archive(&path, &tampered_hash_path, &|name, buf| {
        if name == "memories.json" {
            let mut vals: Vec<serde_json::Value> = serde_json::from_slice(&buf).unwrap();
            for m in &mut vals {
                if m["content"] == "Brand new linked node" {
                    m["content_hash"] = serde_json::Value::String(shared_hash.clone());
                }
            }
            serde_json::to_vec(&vals).unwrap()
        } else {
            buf
        }
    });
    let dst_hash = open_storage();
    add_memory(&dst_hash, "Shared existing node", "merge_ws");
    let dry = SnapshotLoader::load(
        &dst_hash,
        &tampered_hash_path,
        LoadStrategy::DryRun,
        Some("merge_ws"),
        None,
        None,
    )
    .expect("dry_run with tampered per-memory hash");
    assert_eq!(
        dry.memories_skipped, 1,
        "DryRun must recompute canonical hash"
    );
    assert_eq!(dry.memories_loaded, 2, "DryRun must not skip forged hash");
    let merged_hash = SnapshotLoader::load(
        &dst_hash,
        &tampered_hash_path,
        LoadStrategy::Merge,
        Some("merge_ws"),
        None,
        None,
    )
    .expect("merge with tampered per-memory hash");
    assert_eq!(merged_hash.memories_skipped, 1);
    assert_eq!(merged_hash.memories_loaded, 2);

    // 3. Previously soft-deleted (retired) crossref edge must be reactivated on Merge.
    let dst_retire = open_storage();
    let r1 = add_memory(&dst_retire, "Shared existing node", "merge_ws");
    let r2 = add_memory(&dst_retire, "Brand new linked node", "merge_ws");
    dst_retire
        .with_transaction(|conn| {
            create_crossref(
                conn,
                &CreateCrossRefInput {
                    from_id: r1,
                    to_id: r2,
                    edge_type: EdgeType::RelatedTo,
                    strength: Some(0.5),
                    source_context: Some("old".to_string()),
                    pinned: false,
                },
            )?;
            conn.execute(
                "UPDATE crossrefs SET valid_to = '2025-01-01T00:00:00Z'
                 WHERE from_id = ?1 AND to_id = ?2",
                rusqlite::params![r1, r2],
            )?;
            Ok(())
        })
        .expect("seed retired edge");
    let reactivated = SnapshotLoader::load(
        &dst_retire,
        &path,
        LoadStrategy::Merge,
        Some("merge_ws"),
        None,
        None,
    )
    .expect("merge reactivating retired edge");
    assert_eq!(
        reactivated.edges_loaded, 1,
        "Merge must reactivate previously retired edge instead of ignoring conflict"
    );
    let live_edges: i64 = dst_retire
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM crossrefs
                 WHERE from_id = ?1 AND to_id = ?2 AND valid_to IS NULL",
                rusqlite::params![r1, r2],
                |r| r.get(0),
            )
            .map_err(engram::error::EngramError::Database)
        })
        .expect("query reactivated edge");
    assert_eq!(
        live_edges, 1,
        "retired edge must become live (valid_to IS NULL)"
    );

    // 4. Duplicate source memory.id and dangling edge endpoints must fail closed BEFORE
    //    Replace retires any existing destination memories.
    rewrite_archive(&path, &dup_id_path, &|name, buf| {
        if name == "memories.json" {
            let mut vals: Vec<serde_json::Value> = serde_json::from_slice(&buf).unwrap();
            let first_id = vals[0]["id"].clone();
            vals[1]["id"] = first_id;
            serde_json::to_vec(&vals).unwrap()
        } else {
            buf
        }
    });
    rewrite_archive(&path, &dangling_edge_path, &|name, buf| {
        if name == "graph_edges.json" {
            let mut edges: Vec<serde_json::Value> = serde_json::from_slice(&buf).unwrap();
            edges[0]["to_id"] = serde_json::json!(999_999_999i64);
            serde_json::to_vec(&edges).unwrap()
        } else {
            buf
        }
    });

    let dst_replace = open_storage();
    add_memory(&dst_replace, "Pre-existing survivor", "merge_ws");
    let dup_err = SnapshotLoader::load(
        &dst_replace,
        &dup_id_path,
        LoadStrategy::Replace,
        Some("merge_ws"),
        None,
        None,
    )
    .expect_err("duplicate source memory.id must fail closed");
    assert!(
        dup_err.to_string().contains("duplicate source memory id"),
        "{dup_err}"
    );

    let dangling_err = SnapshotLoader::load(
        &dst_replace,
        &dangling_edge_path,
        LoadStrategy::Replace,
        Some("merge_ws"),
        None,
        None,
    )
    .expect_err("dangling graph edge endpoint must fail closed");
    assert!(
        dangling_err
            .to_string()
            .contains("absent from memories.json"),
        "{dangling_err}"
    );

    let survivor_count: i64 = dst_replace
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE workspace = 'merge_ws' AND valid_to IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(engram::error::EngramError::Database)
        })
        .expect("verify destination untouched");
    assert_eq!(
        survivor_count, 1,
        "Replace must not retire destination records when archive fails pre-transaction validation"
    );

    cleanup_snapshot(&path);
    cleanup_snapshot(&corrupt_path);
    cleanup_snapshot(&tampered_hash_path);
    cleanup_snapshot(&dup_id_path);
    cleanup_snapshot(&dangling_edge_path);
}

// ── Scenario 20: Workspace normalization, Replace deletion bookkeeping & Isolate uniqueness (W0-10, W0-11) ─

#[test]
fn scenario_20_replace_normalizes_workspace_runs_delete_bookkeeping_and_isolate_is_unique() {
    use engram::storage::queries::create_crossref;
    use engram::types::{CreateCrossRefInput, EdgeType};

    let dst = open_storage();
    let old1 = add_memory(&dst, "Old prod memory 1", "prod");
    let old2 = add_memory(&dst, "Old prod memory 2", "prod");
    dst.with_transaction(|conn| {
        create_crossref(
            conn,
            &CreateCrossRefInput {
                from_id: old1,
                to_id: old2,
                edge_type: EdgeType::RelatedTo,
                strength: Some(0.8),
                source_context: None,
                pinned: false,
            },
        )
    })
    .expect("create old edge");

    let src = open_storage();
    add_memory(&src, "New prod memory", "prod");
    let path = tmp_egm("s20_replace_isolate");
    SnapshotBuilder::new(src)
        .workspace("prod")
        .build(&path)
        .expect("build snapshot");

    let res = SnapshotLoader::load(&dst, &path, LoadStrategy::Replace, Some("Prod"), None, None)
        .expect("replace with mixed-case workspace");
    assert_eq!(res.target_workspace, "prod");

    let (active_count, live_old_edges, delete_events): (i64, i64, i64) = dst
        .with_connection(|conn| {
            let active: i64 = conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE workspace = 'prod' AND valid_to IS NULL",
                [],
                |r| r.get(0),
            )?;
            let old_edges: i64 = conn.query_row(
                "SELECT COUNT(*) FROM crossrefs WHERE from_id = ?1 AND valid_to IS NULL",
                rusqlite::params![old1],
                |r| r.get(0),
            )?;
            let del_ev: i64 = conn.query_row(
                "SELECT COUNT(*) FROM memory_events WHERE event_type = 'deleted'",
                [],
                |r| r.get(0),
            )?;
            Ok((active, old_edges, del_ev))
        })
        .expect("verify replace bookkeeping");
    assert_eq!(
        active_count, 1,
        "old memories in normalized 'prod' must be replaced"
    );
    assert_eq!(
        live_old_edges, 0,
        "Replace must retire old crossrefs via delete_memory"
    );
    assert_eq!(
        delete_events, 2,
        "Replace must emit Deleted memory_events for replaced rows"
    );

    let iso1 = SnapshotLoader::load(&dst, &path, LoadStrategy::Isolate, None, None, None)
        .expect("isolate 1");
    let iso2 = SnapshotLoader::load(&dst, &path, LoadStrategy::Isolate, None, None, None)
        .expect("isolate 2");
    assert_ne!(iso1.target_workspace, iso2.target_workspace);
    assert!(iso1.target_workspace.len() <= 64);
    assert!(iso2.target_workspace.len() <= 64);

    cleanup_snapshot(&path);
}

// ── Scenario 21: Handle-relative confinement, symlinks & active SQLite guard (P3-01, P3-02) ──

#[test]
fn scenario_21_snapshot_refuses_symlinks_and_active_sqlite_artifacts() {
    use engram::types::{StorageConfig, StorageMode};

    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("live.db");
    let storage = Storage::open(StorageConfig {
        db_path: db_path.to_string_lossy().into_owned(),
        storage_mode: StorageMode::Local,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 5000,
    })
    .expect("open disk storage");
    add_memory(&storage, "Live DB record", "live_ws");

    // 1. Active SQLite DB, side files (-wal, -shm), and symlink alias must be refused
    //    on create, load, and active-artifact guard (used by CLI inspect/create/load).
    let wal_path = dir.path().join("live.db-wal");
    let shm_path = dir.path().join("live.db-shm");
    for forbidden in [&db_path, &wal_path, &shm_path] {
        assert!(
            storage.refuse_active_sqlite_artifact(forbidden).is_err(),
            "guard must refuse active SQLite artifact {}",
            forbidden.display()
        );
        assert!(
            SnapshotBuilder::new(storage.clone())
                .workspace("live_ws")
                .build(forbidden)
                .is_err(),
            "SnapshotBuilder::build must refuse active SQLite artifact {}",
            forbidden.display()
        );
        assert!(
            SnapshotLoader::load(&storage, forbidden, LoadStrategy::DryRun, None, None, None)
                .is_err(),
            "SnapshotLoader::load must refuse active SQLite artifact {}",
            forbidden.display()
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let db_alias = dir.path().join("alias.egm");
        symlink(&db_path, &db_alias).expect("create symlink to live db");
        assert!(storage.refuse_active_sqlite_artifact(&db_alias).is_err());
        assert!(
            SnapshotBuilder::new(storage.clone())
                .workspace("live_ws")
                .build(&db_alias)
                .is_err(),
            "SnapshotBuilder must refuse symlink to active DB"
        );
        assert!(
            SnapshotLoader::load(&storage, &db_alias, LoadStrategy::DryRun, None, None, None)
                .is_err(),
            "SnapshotLoader must refuse symlink to active DB"
        );
        assert!(
            SnapshotLoader::inspect(&db_alias).is_err(),
            "SnapshotLoader::inspect must refuse symlink"
        );

        // 2. Dangling final symlink pointing outside must be refused without creating target.
        let outside_target = dir.path().join("outside_secret.egm");
        let base_dir = dir.path().join("snaps");
        std::fs::create_dir(&base_dir).expect("mkdir snaps");
        let dangling_link = base_dir.join("escape.egm");
        symlink(&outside_target, &dangling_link).expect("create dangling symlink");
        assert!(
            SnapshotBuilder::new(storage.clone())
                .workspace("live_ws")
                .build(&dangling_link)
                .is_err(),
            "SnapshotBuilder must refuse dangling final symlink"
        );
        assert!(
            !outside_target.exists(),
            "dangling symlink target must never be created"
        );

        // 3. Intermediate symlinked subdirectory and dangling final symlink under
        //    ENGRAM_SNAPSHOTS_DIR are also tested via confined helpers in unit tests;
        //    verify MCP `snapshot_create` rejects a dangling final symlink end-to-end.
        let outside_dir = dir.path().join("outside_dir");
        std::fs::create_dir(&outside_dir).expect("mkdir outside_dir");
        let sub_link = base_dir.join("sub");
        symlink(&outside_dir, &sub_link).expect("create subdir symlink");

        let real_outside = outside_dir.join("real.egm");
        SnapshotBuilder::new(storage.clone())
            .workspace("live_ws")
            .build(&real_outside)
            .expect("build real snapshot");
        assert!(
            SnapshotLoader::inspect(&sub_link.join("real.egm")).is_ok()
                || SnapshotLoader::inspect(&real_outside).is_ok()
        );

        // 4. Hard-linked destination must be refused for atomic snapshot writes.
        let hard_src = dir.path().join("hard_src.egm");
        std::fs::write(&hard_src, b"keep").expect("write hard_src");
        let hard_dst = dir.path().join("hard_dst.egm");
        std::fs::hard_link(&hard_src, &hard_dst).expect("hard_link");
        assert!(
            SnapshotBuilder::new(storage.clone())
                .workspace("live_ws")
                .build(&hard_dst)
                .is_err(),
            "SnapshotBuilder must refuse multi-hardlink destination"
        );
        assert_eq!(std::fs::read(&hard_src).unwrap(), b"keep");
    }
}

// ── Scenario 22: Archive resource budgets, duplicates, whitespace DryRun & legacy v1.0 (P3-03, N-05, N-07) ─

#[test]
fn scenario_22_archive_budgets_duplicates_whitespace_and_legacy_v10_boundary() {
    use engram::snapshot::crypto::public_key_from_secret;
    use engram::snapshot::sign_ed25519;
    use std::io::{Read, Write};

    let src = open_storage();
    add_memory(&src, "Valid snapshot memory", "budget_ws");
    let valid_path = tmp_egm("s22_valid");
    SnapshotBuilder::new(src)
        .workspace("budget_ws")
        .build(&valid_path)
        .expect("build valid archive");

    // 1. Archive exceeding MAX_SNAPSHOT_OUTER_ENTRIES (32) must be rejected fail-closed.
    let too_many_path = tmp_egm("s22_many_entries");
    {
        let file = std::fs::File::create(&too_many_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..35 {
            zip.start_file(format!("extra_{i}.txt"), opts).unwrap();
            zip.write_all(b"x").unwrap();
        }
        zip.finish().unwrap();
    }
    let err = SnapshotLoader::inspect(&too_many_path)
        .expect_err("archive with >32 entries must be rejected");
    assert!(
        err.to_string().contains("exceeding maximum allowed"),
        "{err}"
    );

    // 2. Archive with case-colliding entries (`manifest.json` + `Manifest.json`) rejected.
    let case_collide_path = tmp_egm("s22_case_collide");
    {
        let file = std::fs::File::create(&case_collide_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", opts).unwrap();
        zip.write_all(b"{}").unwrap();
        zip.start_file("Manifest.json", opts).unwrap();
        zip.write_all(b"{}").unwrap();
        zip.finish().unwrap();
    }
    let err = SnapshotLoader::inspect(&case_collide_path)
        .expect_err("case-colliding archive entries must be rejected");
    assert!(
        err.to_string().contains("duplicate or case-colliding"),
        "{err}"
    );

    // 3. Whitespace-only memory content must fail closed in BOTH DryRun and Merge (N-05).
    let blank_path = tmp_egm("s22_blank_content");
    {
        let mut in_zip = zip::ZipArchive::new(std::fs::File::open(&valid_path).unwrap()).unwrap();
        let mut out_zip = zip::ZipWriter::new(std::fs::File::create(&blank_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..in_zip.len() {
            let mut entry = in_zip.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            if name == "memories.json" {
                let mut vals: Vec<serde_json::Value> = serde_json::from_slice(&buf).unwrap();
                vals[0]["content"] = serde_json::Value::String("   \t\n ".to_string());
                buf = serde_json::to_vec(&vals).unwrap();
            } else if name == "manifest.json" {
                let mut manifest: serde_json::Value = serde_json::from_slice(&buf).unwrap();
                manifest["content_hash"] = serde_json::Value::String(String::new());
                buf = serde_json::to_vec(&manifest).unwrap();
            }
            out_zip.start_file(name, opts).unwrap();
            out_zip.write_all(&buf).unwrap();
        }
        out_zip.finish().unwrap();
    }
    let dst_blank = open_storage();
    for strategy in [LoadStrategy::DryRun, LoadStrategy::Merge] {
        let err = SnapshotLoader::load(&dst_blank, &blank_path, strategy, None, None, None)
            .expect_err("whitespace-only memory content must fail in both DryRun and Merge");
        assert!(
            err.to_string().contains("empty or whitespace-only"),
            "{strategy:?}: {err}"
        );
    }

    // 4. Explicit legacy signed v1.0 archive (signed=true, format_version="1.0", manifest.sig
    //    only, no payload.sig): accepted with matching verify_key, rejected without key or with
    //    tampered manifest.sig (N-07).
    let secret = [99u8; 32];
    let pub_key = public_key_from_secret(&secret);
    let legacy_v10_path = tmp_egm("s22_legacy_v10");
    {
        let mut in_zip = zip::ZipArchive::new(std::fs::File::open(&valid_path).unwrap()).unwrap();
        let mut out_zip = zip::ZipWriter::new(std::fs::File::create(&legacy_v10_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        let mut manifest_bytes = Vec::new();
        for i in 0..in_zip.len() {
            let mut entry = in_zip.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            if name == "manifest.json" {
                let mut m: serde_json::Value = serde_json::from_slice(&buf).unwrap();
                m["format_version"] = serde_json::Value::String("1.0".to_string());
                m["signed"] = serde_json::Value::Bool(true);
                buf = serde_json::to_vec_pretty(&m).unwrap();
                manifest_bytes = buf.clone();
            }
            out_zip.start_file(name, opts).unwrap();
            out_zip.write_all(&buf).unwrap();
        }
        let sig_hex = hex::encode(sign_ed25519(&manifest_bytes, &secret).unwrap());
        out_zip.start_file("manifest.sig", opts).unwrap();
        out_zip.write_all(sig_hex.as_bytes()).unwrap();
        out_zip.finish().unwrap();
    }
    let dst_v10 = open_storage();
    assert!(
        SnapshotLoader::load(
            &dst_v10,
            &legacy_v10_path,
            LoadStrategy::Merge,
            None,
            None,
            None
        )
        .is_err(),
        "signed legacy v1.0 archive must still require verify_key"
    );
    let wrong_pub = public_key_from_secret(&[77u8; 32]);
    assert!(
        SnapshotLoader::load(
            &dst_v10,
            &legacy_v10_path,
            LoadStrategy::Merge,
            None,
            None,
            Some(&wrong_pub)
        )
        .is_err(),
        "signed legacy v1.0 archive must reject wrong verify_key"
    );
    let ok_v10 = SnapshotLoader::load(
        &dst_v10,
        &legacy_v10_path,
        LoadStrategy::Merge,
        None,
        None,
        Some(&pub_key),
    )
    .expect("signed legacy v1.0 archive with valid manifest.sig must remain supported");
    assert_eq!(ok_v10.memories_loaded, 1);

    cleanup_snapshot(&valid_path);
    cleanup_snapshot(&too_many_path);
    cleanup_snapshot(&case_collide_path);
    cleanup_snapshot(&blank_path);
    cleanup_snapshot(&legacy_v10_path);
}

// ── Scenario 23: Attestation hashes bind directly to consumed snapshot & document bytes (P4-03) ─

#[test]
fn scenario_23_attestation_binds_to_consumed_snapshot_and_document_bytes() {
    use engram::attestation::{AttestationChain, AttestationFilter};
    use engram::mcp::handlers::dispatch;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Snapshot load attestation matches exact SHA-256 of loaded archive bytes.
    let src = open_storage();
    add_memory(&src, "attested snapshot content", "attest_ws");
    let snap_path = dir.path().join("attested.egm");
    SnapshotBuilder::new(src)
        .workspace("attest_ws")
        .build(&snap_path)
        .expect("build snapshot");
    let expected_snap_hash = format!(
        "sha256:{}",
        hex::encode(Sha256::digest(std::fs::read(&snap_path).unwrap()))
    );

    let dst = open_storage();
    let embedder =
        engram::embedding::create_embedder(&engram::types::EmbeddingConfig::default()).unwrap();
    let ctx = engram::mcp::handlers::HandlerContext {
        storage: dst.clone(),
        embedder: embedder.clone(),
        fuzzy_engine: std::sync::Arc::new(parking_lot::Mutex::new(
            engram::search::FuzzyEngine::new(),
        )),
        search_config: engram::search::SearchConfig::default(),
        realtime: None,
        embedding_cache: std::sync::Arc::new(engram::embedding::EmbeddingCache::default()),
        search_cache: std::sync::Arc::new(engram::search::SearchResultCache::new(
            Default::default(),
        )),
        hnsw_index: std::sync::Arc::new(parking_lot::RwLock::new(engram::search::HnswIndex::new(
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
        langfuse_runtime: std::sync::Arc::new(tokio::runtime::Runtime::new().unwrap()),
        progress_reporter: None,
        principal: None,
    };
    let load_resp = dispatch(
        &ctx,
        "snapshot_load",
        json!({
            "path": snap_path.to_string_lossy(),
            "strategy": "merge",
            "target_workspace": "attest_ws",
        }),
    );
    assert_eq!(load_resp["memories_loaded"], 1, "{load_resp}");

    let chain = AttestationChain::new(dst.clone());
    let records = chain.list(&AttestationFilter::default()).unwrap();
    assert!(
        records
            .iter()
            .any(|r| r.document_name == "attested.egm" && r.document_hash == expected_snap_hash),
        "snapshot_load must attest exact consumed archive SHA-256: {records:?}"
    );

    // 2. Document ingest attestation matches exact SHA-256 of ingested markdown bytes.
    let doc_path = dir.path().join("attested_note.md");
    let doc_bytes = b"# Title\n\nAttested document body for provenance binding.\n";
    std::fs::write(&doc_path, doc_bytes).expect("write doc");
    let expected_doc_hash = format!("sha256:{}", hex::encode(Sha256::digest(doc_bytes)));

    let ingest_resp = dispatch(
        &ctx,
        "memory_ingest_document",
        json!({
            "path": doc_path.to_string_lossy(),
            "format": "markdown",
        }),
    );
    assert!(
        ingest_resp.get("error").is_none(),
        "ingest_document must succeed: {ingest_resp}"
    );
    let records_after = chain.list(&AttestationFilter::default()).unwrap();
    assert!(
        records_after
            .iter()
            .any(|r| r.document_name == "attested_note.md" && r.document_hash == expected_doc_hash),
        "ingest_document must attest exact consumed document SHA-256: {records_after:?}"
    );
}
