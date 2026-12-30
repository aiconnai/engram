//! Snapshot loader — loads .egm archives into storage with configurable strategies

use std::io::Read;
use std::path::Path;

use chrono::Utc;

use crate::error::{EngramError, Result};
use crate::storage::Storage;
use crate::types::{CreateMemoryInput, DedupMode, Memory, MemoryTier};

use super::builder::{
    compute_encrypted_payload_digest, compute_plaintext_payload_digest, SnapshotEdge,
};
use super::crypto::decrypt_aes256;
use super::types::{LoadResult, LoadStrategy, SnapshotInfo, SnapshotManifest};

/// Sanitize a zip entry name, rejecting path traversal and null bytes.
///
/// Returns `Ok(name)` for safe names, or an `Err` if the name contains
/// `..` components or null bytes that could be used for directory traversal.
#[allow(dead_code)]
pub(crate) fn sanitize_zip_entry(name: &str) -> Result<&str> {
    if name.is_empty() {
        return Err(EngramError::InvalidInput(
            "zip entry name must not be empty".to_string(),
        ));
    }
    if name.contains('\0') {
        return Err(EngramError::InvalidInput(
            "zip entry name must not contain null bytes".to_string(),
        ));
    }
    if name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
        return Err(EngramError::InvalidInput(format!(
            "zip entry name '{}' contains invalid path separators",
            name
        )));
    }
    for component in std::path::Path::new(name).components() {
        if matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        ) {
            return Err(EngramError::InvalidInput(format!(
                "zip entry name '{}' contains path traversal sequence",
                name
            )));
        }
    }
    Ok(name)
}

/// Maximum allowed uncompressed size for any single snapshot entry (256 MiB).
/// Protects against zip decompression bombs (CWE-409).
pub const MAX_SNAPSHOT_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum allowed compressed size of the outer `.egm` archive file (512 MiB).
const MAX_SNAPSHOT_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum aggregate decompressed bytes read across all entries of a snapshot (512 MiB).
const MAX_SNAPSHOT_TOTAL_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum number of ZIP entries permitted in an outer `.egm` archive.
const MAX_SNAPSHOT_OUTER_ENTRIES: usize = 32;

/// Maximum number of ZIP entries permitted in an encrypted inner archive.
const MAX_SNAPSHOT_INNER_ENTRIES: usize = 16;

/// Maximum serialized central-directory size permitted before `ZipArchive::new` allocates (1 MiB).
const MAX_SNAPSHOT_CENTRAL_DIR_BYTES: u64 = 1024 * 1024;

/// Fixed member-name allowlists for outer and inner `.egm` archives (prevents
/// unexpected entries and Unicode/case-normalization collisions by construction).
const ALLOWED_OUTER_ENTRIES: &[&str] = &[
    "manifest.json",
    "manifest.sig",
    "payload.sig",
    "payload.enc",
    "memories.json",
    "entities.json",
    "graph_edges.json",
    "README.md",
];

const ALLOWED_INNER_ENTRIES: &[&str] = &["memories.json", "entities.json", "graph_edges.json"];

/// Maximum snapshot size buffered in memory for single-read cryptographic
/// attestation binding (100 MiB, matching `attestation::chain::MAX_DOCUMENT_BYTES`).
const MAX_SNAPSHOT_ATTESTABLE_BYTES: u64 = 100 * 1024 * 1024;

/// Maximum wall-clock execution budget for inspecting or loading a snapshot archive.
const MAX_SNAPSHOT_EXECUTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

struct ExtractionBudget {
    remaining_bytes: u64,
    deadline: std::time::Instant,
}

impl ExtractionBudget {
    fn new(total_bytes: u64, timeout: std::time::Duration) -> Self {
        Self {
            remaining_bytes: total_bytes,
            deadline: std::time::Instant::now() + timeout,
        }
    }

    fn check_deadline(&self) -> Result<()> {
        if std::time::Instant::now() > self.deadline {
            return Err(EngramError::InvalidInput(
                "Snapshot archive processing exceeded execution time limit".to_string(),
            ));
        }
        Ok(())
    }

    fn consume(&mut self, bytes: u64) -> Result<()> {
        self.remaining_bytes = self.remaining_bytes.checked_sub(bytes).ok_or_else(|| {
            EngramError::InvalidInput(format!(
                "Snapshot archive aggregate decompressed size exceeds maximum allowed budget of {} bytes (decompression bomb guard)",
                MAX_SNAPSHOT_TOTAL_EXTRACTED_BYTES
            ))
        })?;
        Ok(())
    }
}

/// Loads .egm snapshot archives into storage
pub struct SnapshotLoader;

impl SnapshotLoader {
    /// Inspect a snapshot file and return metadata without loading any memories.
    pub fn inspect(path: &Path) -> Result<SnapshotInfo> {
        Self::inspect_confined(None, path, None)
    }

    pub(crate) fn inspect_confined(
        storage: Option<&Storage>,
        path: &Path,
        base_dir: Option<&Path>,
    ) -> Result<SnapshotInfo> {
        let mut budget = ExtractionBudget::new(
            MAX_SNAPSHOT_TOTAL_EXTRACTED_BYTES,
            MAX_SNAPSHOT_EXECUTION_TIMEOUT,
        );
        let file = super::fs_safe::open_snapshot_for_read(storage, path, base_dir)?;
        let file_size_bytes = file.metadata()?.len();
        if file_size_bytes > MAX_SNAPSHOT_ARCHIVE_BYTES {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot archive size ({} bytes) exceeds maximum allowed {} bytes",
                file_size_bytes, MAX_SNAPSHOT_ARCHIVE_BYTES
            )));
        }

        // Preflight EOCD / ZIP64 + central directory BEFORE `ZipArchive::with_config`
        // allocates metadata, enforcing `ArchiveOffset::Known(0)` so parser and
        // preflight interpret the exact same archive structure.
        let mut archive = Self::open_zip_archive_strict(
            file,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            budget.deadline,
            "outer archive",
        )?;

        let files = Self::validate_zip_archive(
            &mut archive,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            ALLOWED_OUTER_ENTRIES,
            budget.deadline,
            "outer archive",
        )?;

        let manifest = Self::read_manifest(&mut archive, &mut budget)?;

        Ok(SnapshotInfo {
            manifest,
            file_size_bytes,
            files,
        })
    }

    /// Load a snapshot into storage using the specified strategy.
    ///
    /// - `strategy`: How to handle conflicts and existing data
    /// - `target_workspace`: Override for the workspace (None = use original workspace)
    /// - `decrypt_key`: Decryption key for encrypted snapshots
    /// - `verify_key`: Public Ed25519 key required for signed snapshots
    ///
    /// # Compatibility Note (Signed Format v1.0 vs v1.1)
    ///
    /// Signed snapshots created with `format_version >= "1.1"` require both
    /// `manifest.sig` and `payload.sig`, cryptographically authenticating the
    /// complete payload (`memories.json`, `entities.json`, `graph_edges.json`, or
    /// `payload.enc` ciphertext) before decryption or deserialization.
    ///
    /// Legacy signed `format_version == "1.0"` archives without `payload.sig`
    /// remain accepted for backward compatibility; they provide a weaker
    /// authenticity guarantee because `manifest.sig` authenticates `manifest.json`
    /// (and indirectly `memories[].content` via `manifest.content_hash`) rather
    /// than raw metadata, entity, or graph-edge bytes.
    pub fn load(
        storage: &Storage,
        path: &Path,
        strategy: LoadStrategy,
        target_workspace: Option<&str>,
        decrypt_key: Option<&[u8; 32]>,
        verify_key: Option<&[u8; 32]>,
    ) -> Result<LoadResult> {
        Self::load_confined(
            storage,
            path,
            None,
            strategy,
            target_workspace,
            decrypt_key,
            verify_key,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_confined(
        storage: &Storage,
        path: &Path,
        base_dir: Option<&Path>,
        strategy: LoadStrategy,
        target_workspace: Option<&str>,
        decrypt_key: Option<&[u8; 32]>,
        verify_key: Option<&[u8; 32]>,
    ) -> Result<LoadResult> {
        Self::load_confined_with_attestation_bytes(
            storage,
            path,
            base_dir,
            strategy,
            target_workspace,
            decrypt_key,
            verify_key,
        )
        .map(|(res, _)| res)
    }

    /// Load a snapshot and return both the [`LoadResult`] and — for archives
    /// within the 100 MiB attestation ceiling — the exact raw archive bytes
    /// read once from the opened descriptor and parsed in memory.
    ///
    /// Reading once into memory eliminates both pathname-reopen attestation
    /// races and in-place file-mutation races between header validation,
    /// signature verification, deserialization, and attestation hashing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_confined_with_attestation_bytes(
        storage: &Storage,
        path: &Path,
        base_dir: Option<&Path>,
        strategy: LoadStrategy,
        target_workspace: Option<&str>,
        decrypt_key: Option<&[u8; 32]>,
        verify_key: Option<&[u8; 32]>,
    ) -> Result<(LoadResult, Option<Vec<u8>>)> {
        let budget = ExtractionBudget::new(
            MAX_SNAPSHOT_TOTAL_EXTRACTED_BYTES,
            MAX_SNAPSHOT_EXECUTION_TIMEOUT,
        );
        let snapshot_origin = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown.egm")
            .to_string();

        let file = super::fs_safe::open_snapshot_for_read(Some(storage), path, base_dir)?;
        let file_size_bytes = file.metadata()?.len();
        if file_size_bytes > MAX_SNAPSHOT_ARCHIVE_BYTES {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot archive size ({} bytes) exceeds maximum allowed {} bytes",
                file_size_bytes, MAX_SNAPSHOT_ARCHIVE_BYTES
            )));
        }

        if file_size_bytes <= MAX_SNAPSHOT_ATTESTABLE_BYTES {
            let mut raw_bytes = Vec::with_capacity(file_size_bytes as usize);
            file.take(MAX_SNAPSHOT_ATTESTABLE_BYTES + 1)
                .read_to_end(&mut raw_bytes)?;
            if (raw_bytes.len() as u64) > MAX_SNAPSHOT_ATTESTABLE_BYTES {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot archive grew beyond {} bytes during read",
                    MAX_SNAPSHOT_ATTESTABLE_BYTES
                )));
            }
            let load_result = Self::load_from_reader(
                storage,
                std::io::Cursor::new(raw_bytes.as_slice()),
                snapshot_origin,
                strategy,
                target_workspace,
                decrypt_key,
                verify_key,
                budget,
            )?;
            Ok((load_result, Some(raw_bytes)))
        } else {
            let load_result = Self::load_from_reader(
                storage,
                file,
                snapshot_origin,
                strategy,
                target_workspace,
                decrypt_key,
                verify_key,
                budget,
            )?;
            Ok((load_result, None))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn load_from_reader<R: std::io::Read + std::io::Seek>(
        storage: &Storage,
        reader: R,
        snapshot_origin: String,
        strategy: LoadStrategy,
        target_workspace: Option<&str>,
        decrypt_key: Option<&[u8; 32]>,
        verify_key: Option<&[u8; 32]>,
        mut budget: ExtractionBudget,
    ) -> Result<LoadResult> {
        // Preflight EOCD / ZIP64 + central directory BEFORE `ZipArchive::with_config`
        // allocates metadata, enforcing `ArchiveOffset::Known(0)` for exact agreement.
        let mut archive = Self::open_zip_archive_strict(
            reader,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            budget.deadline,
            "outer archive",
        )?;

        // Enforce entry-count cap, central/local header consistency, allowlist, no
        // duplicates, no overlapping entries, no symlinks/special files, and
        // declared-size budgets before reading or authenticating any entry.
        let _ = Self::validate_zip_archive(
            &mut archive,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            ALLOWED_OUTER_ENTRIES,
            budget.deadline,
            "outer archive",
        )?;

        let manifest_bytes = Self::read_entry_bytes(&mut archive, "manifest.json", &mut budget)?;
        let manifest_str = std::str::from_utf8(&manifest_bytes).map_err(|e| {
            EngramError::Storage(format!("Entry 'manifest.json' is not valid UTF-8: {e}"))
        })?;
        let manifest: SnapshotManifest = serde_json::from_str(manifest_str)
            .map_err(|e| EngramError::Storage(format!("Failed to parse snapshot manifest: {e}")))?;

        // Verify Ed25519 signature fail-closed whenever the snapshot claims to be signed,
        // or whenever a caller explicitly supplies a verification key.
        let verified_pub_key = if manifest.signed {
            let pub_key = verify_key.ok_or_else(|| {
                EngramError::Encryption(
                    "Snapshot is signed; a verify_key is required to verify its signature"
                        .to_string(),
                )
            })?;
            let sig_raw_bytes = Self::read_entry_bytes(&mut archive, "manifest.sig", &mut budget)?;
            let sig_hex_str = std::str::from_utf8(&sig_raw_bytes)
                .map_err(|e| EngramError::Encryption(format!("Invalid signature encoding: {e}")))?;
            let sig_bytes = hex::decode(sig_hex_str.trim())
                .map_err(|e| EngramError::Encryption(format!("Invalid signature hex: {e}")))?;
            let valid = super::crypto::verify_ed25519(&manifest_bytes, &sig_bytes, pub_key)?;
            if !valid {
                return Err(EngramError::Encryption(
                    "Snapshot signature verification failed".to_string(),
                ));
            }
            Some(pub_key)
        } else if verify_key.is_some() {
            return Err(EngramError::Encryption(
                "Snapshot is not signed but signature verification was requested".to_string(),
            ));
        } else {
            None
        };

        // Load content (plaintext or decrypted), authenticating full payload via `payload.sig`
        // BEFORE decryption or JSON deserialization on v1.1+ signed archives (and whenever
        // `payload.sig` is present on legacy v1.0 signed archives).
        let (memories, edges) = if manifest.encrypted {
            let ciphertext = Self::read_entry_bytes(&mut archive, "payload.enc", &mut budget)?;
            if let Some(pub_key) = verified_pub_key {
                let payload_sig_opt =
                    Self::read_optional_entry_bytes(&mut archive, "payload.sig", &mut budget)?;
                let requires_payload_sig = manifest.format_version != "1.0";
                match payload_sig_opt {
                    Some(sig_raw) => {
                        let digest = compute_encrypted_payload_digest(&manifest_bytes, &ciphertext);
                        Self::verify_hex_signature(&digest, &sig_raw, pub_key, "payload.sig")?;
                    }
                    None if requires_payload_sig => {
                        return Err(EngramError::Encryption(
                            "Signed snapshot format >= 1.1 is missing required payload.sig"
                                .to_string(),
                        ));
                    }
                    None => {}
                }
            }
            let key = decrypt_key.ok_or_else(|| {
                EngramError::Encryption(
                    "Snapshot is encrypted but no decryption key was provided".to_string(),
                )
            })?;
            Self::decrypt_and_parse_inner(&ciphertext, key, manifest.edge_count, &mut budget)?
        } else {
            let memories_bytes =
                Self::read_entry_bytes(&mut archive, "memories.json", &mut budget)?;
            let edges_bytes_opt =
                Self::read_optional_entry_bytes(&mut archive, "graph_edges.json", &mut budget)?;
            if let Some(pub_key) = verified_pub_key {
                let payload_sig_opt =
                    Self::read_optional_entry_bytes(&mut archive, "payload.sig", &mut budget)?;
                let requires_payload_sig = manifest.format_version != "1.0";
                match payload_sig_opt {
                    Some(sig_raw) => {
                        let entities_bytes =
                            Self::read_entry_bytes(&mut archive, "entities.json", &mut budget)?;
                        let edges_bytes = edges_bytes_opt.as_deref().ok_or_else(|| {
                            EngramError::Encryption(
                                "Signed snapshot missing graph_edges.json covered by payload.sig"
                                    .to_string(),
                            )
                        })?;
                        let digest = compute_plaintext_payload_digest(
                            &manifest_bytes,
                            &memories_bytes,
                            &entities_bytes,
                            edges_bytes,
                        );
                        Self::verify_hex_signature(&digest, &sig_raw, pub_key, "payload.sig")?;
                    }
                    None if requires_payload_sig => {
                        return Err(EngramError::Encryption(
                            "Signed snapshot format >= 1.1 is missing required payload.sig"
                                .to_string(),
                        ));
                    }
                    None => {}
                }
            }
            let memories: Vec<Memory> = Self::parse_json_bytes(&memories_bytes, "memories.json")?;
            let edges: Vec<SnapshotEdge> = match edges_bytes_opt {
                Some(bytes) => Self::parse_json_bytes(&bytes, "graph_edges.json")?,
                None if manifest.edge_count == 0 => Vec::new(),
                None => {
                    return Err(EngramError::Storage(format!(
                        "Snapshot manifest declares {} edges but graph_edges.json is missing",
                        manifest.edge_count
                    )));
                }
            };
            (memories, edges)
        };

        // Reconcile declared manifest counts against decoded payload before opening any transaction.
        if memories.len() != manifest.memory_count {
            return Err(EngramError::Storage(format!(
                "Snapshot memory count mismatch: manifest declares {}, found {}",
                manifest.memory_count,
                memories.len()
            )));
        }
        if edges.len() != manifest.edge_count {
            return Err(EngramError::Storage(format!(
                "Snapshot edge count mismatch: manifest declares {}, found {}",
                manifest.edge_count,
                edges.len()
            )));
        }

        // Validate source memory ID uniqueness, non-empty content invariant (shared between
        // DryRun and live strategies), and graph referential integrity BEFORE opening any
        // write transaction or mutating destination records.
        let mut source_memory_ids = std::collections::HashSet::with_capacity(memories.len());
        for memory in &memories {
            if memory.content.trim().is_empty() {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot memory id {} has empty or whitespace-only content",
                    memory.id
                )));
            }
            if !source_memory_ids.insert(memory.id) {
                return Err(EngramError::Storage(format!(
                    "Snapshot contains duplicate source memory id {}",
                    memory.id
                )));
            }
        }
        for edge in &edges {
            if !source_memory_ids.contains(&edge.from_id)
                || !source_memory_ids.contains(&edge.to_id)
            {
                return Err(EngramError::Storage(format!(
                    "Snapshot graph edge ({} -> {}) references a memory id absent from memories.json",
                    edge.from_id, edge.to_id
                )));
            }
        }

        // Verify content hash integrity if present
        if !manifest.content_hash.is_empty() {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            for m in &memories {
                hasher.update(m.content.as_bytes());
            }
            let calculated_hash = hex::encode(hasher.finalize());
            if calculated_hash != manifest.content_hash {
                return Err(EngramError::Storage(format!(
                    "Snapshot content hash mismatch: expected {}, calculated {}",
                    manifest.content_hash, calculated_hash
                )));
            }
        }

        budget.check_deadline()?;

        // DryRun: resolve normalized target workspace and return counts without mutating storage.
        if strategy == LoadStrategy::DryRun {
            let resolved_workspace =
                Self::resolve_non_isolate_workspace(target_workspace, &memories)?;
            return Self::dry_run(storage, &memories, &resolved_workspace);
        }

        let now = Utc::now();
        let now_str = now.to_rfc3339();

        // Execute the entire load (atomic Isolate uniqueness allocation + Replace canonical
        // deletes + scoped Merge dedup + memory inserts + embedding jobs + provenance +
        // graph edges) inside a single atomic BEGIN IMMEDIATE transaction.
        let (resolved_workspace, memories_loaded, memories_skipped, edges_loaded) =
            storage.with_transaction(|conn| {
                use crate::storage::queries::{
                    compute_content_hash, create_memory, delete_memory, find_by_content_hash,
                };

                let resolved_workspace = if strategy == LoadStrategy::Isolate {
                    Self::allocate_isolated_workspace_in_tx(
                        conn,
                        target_workspace,
                        &manifest,
                        &memories,
                    )?
                } else {
                    Self::resolve_non_isolate_workspace(target_workspace, &memories)?
                };

                if strategy == LoadStrategy::Replace {
                    let existing_ids: Vec<i64> = {
                        let mut stmt = conn.prepare(
                            "SELECT id FROM memories WHERE workspace = ?1 AND valid_to IS NULL",
                        )?;
                        let rows = stmt
                            .query_map(rusqlite::params![resolved_workspace], |row| row.get(0))?
                            .collect::<std::result::Result<Vec<i64>, _>>()?;
                        rows
                    };
                    for old_id in existing_ids {
                        delete_memory(conn, old_id)?;
                    }
                }

                let mut memories_loaded = 0usize;
                let mut memories_skipped = 0usize;
                let mut id_map: std::collections::HashMap<i64, i64> =
                    std::collections::HashMap::new();

                use rusqlite::OptionalExtension as _;

                for memory in &memories {
                    if strategy == LoadStrategy::Merge {
                        // Always recompute the canonical content hash from `memory.content`
                        // rather than trusting the serialized `memory.content_hash` field.
                        let hash = compute_content_hash(&memory.content);
                        if let Some(existing) = find_by_content_hash(
                            conn,
                            &hash,
                            &memory.scope,
                            Some(&resolved_workspace),
                        )? {
                            id_map.insert(memory.id, existing.id);
                            memories_skipped += 1;
                            continue;
                        }
                    }

                    let ttl_seconds = match memory.tier {
                        MemoryTier::Permanent => None,
                        MemoryTier::Daily => memory
                            .expires_at
                            .map(|exp| (exp - now).num_seconds().max(1)),
                    };

                    let input = CreateMemoryInput {
                        content: memory.content.clone(),
                        memory_type: memory.memory_type,
                        tags: memory.tags.clone(),
                        metadata: memory.metadata.clone(),
                        importance: Some(memory.importance),
                        scope: memory.scope.clone(),
                        workspace: Some(resolved_workspace.clone()),
                        tier: memory.tier,
                        defer_embedding: true,
                        ttl_seconds,
                        dedup_mode: DedupMode::Allow,
                        dedup_threshold: None,
                        event_time: memory.event_time,
                        event_duration_seconds: memory.event_duration_seconds,
                        trigger_pattern: memory.trigger_pattern.clone(),
                        summary_of_id: None,
                        media_url: memory.media_url.clone(),
                    };

                    let new_memory = create_memory(conn, &input)?;
                    crate::embedding::enqueue_embedding_job(conn, new_memory.id)?;

                    conn.execute(
                        "UPDATE memories SET snapshot_origin = ?1, snapshot_loaded_at = ?2 WHERE id = ?3",
                        rusqlite::params![snapshot_origin, now_str, new_memory.id],
                    )?;

                    id_map.insert(memory.id, new_memory.id);
                    memories_loaded += 1;
                }

                let mut edges_loaded = 0usize;
                for edge in &edges {
                    let new_from = *id_map.get(&edge.from_id).ok_or_else(|| {
                        EngramError::Storage(format!(
                            "Snapshot graph edge source id {} missing from mapped memories",
                            edge.from_id
                        ))
                    })?;
                    let new_to = *id_map.get(&edge.to_id).ok_or_else(|| {
                        EngramError::Storage(format!(
                            "Snapshot graph edge target id {} missing from mapped memories",
                            edge.to_id
                        ))
                    })?;

                    // Explicit conflict handling on UNIQUE(from_id, to_id, edge_type):
                    // - absent: insert a new active edge
                    // - live (valid_to IS NULL): preserve existing live relationship
                    // - retired (valid_to IS NOT NULL): reactivate according to Merge semantics
                    let existing_valid_to: Option<Option<String>> = conn
                        .query_row(
                            "SELECT valid_to FROM crossrefs
                             WHERE from_id = ?1 AND to_id = ?2 AND edge_type = ?3",
                            rusqlite::params![new_from, new_to, &edge.edge_type],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(EngramError::Database)?;

                    match existing_valid_to {
                        None => {
                            conn.execute(
                                "INSERT INTO crossrefs
                                     (from_id, to_id, edge_type, score, confidence, strength,
                                      source, source_context, created_at, valid_from)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'snapshot', ?7, ?8, ?9)",
                                rusqlite::params![
                                    new_from,
                                    new_to,
                                    &edge.edge_type,
                                    edge.score,
                                    edge.confidence,
                                    edge.strength,
                                    &edge.source_context,
                                    &now_str,
                                    &now_str,
                                ],
                            )
                            .map_err(EngramError::Database)?;
                            edges_loaded += 1;
                        }
                        Some(None) => {
                            // Live edge already exists — preserve existing relationship.
                        }
                        Some(Some(_)) => {
                            conn.execute(
                                "UPDATE crossrefs
                                 SET score = ?4, confidence = ?5, strength = ?6,
                                     source = 'snapshot', source_context = ?7,
                                     valid_from = ?8, valid_to = NULL
                                 WHERE from_id = ?1 AND to_id = ?2 AND edge_type = ?3",
                                rusqlite::params![
                                    new_from,
                                    new_to,
                                    &edge.edge_type,
                                    edge.score,
                                    edge.confidence,
                                    edge.strength,
                                    &edge.source_context,
                                    &now_str,
                                ],
                            )
                            .map_err(EngramError::Database)?;
                            edges_loaded += 1;
                        }
                    }
                }

                Ok((
                    resolved_workspace,
                    memories_loaded,
                    memories_skipped,
                    edges_loaded,
                ))
            })?;

        Ok(LoadResult {
            strategy,
            memories_loaded,
            memories_skipped,
            entities_loaded: 0, // Entity re-insertion requires full extraction pipeline
            edges_loaded,
            target_workspace: resolved_workspace,
            snapshot_origin,
        })
    }

    // -------------------------------------------------------------------------
    // Private helpers
    // -------------------------------------------------------------------------

    fn verify_hex_signature(
        message: &[u8],
        sig_raw_bytes: &[u8],
        pub_key: &[u8; 32],
        label: &str,
    ) -> Result<()> {
        let sig_hex_str = std::str::from_utf8(sig_raw_bytes)
            .map_err(|e| EngramError::Encryption(format!("Invalid {label} encoding: {e}")))?;
        let sig_bytes = hex::decode(sig_hex_str.trim())
            .map_err(|e| EngramError::Encryption(format!("Invalid {label} hex: {e}")))?;
        let valid = super::crypto::verify_ed25519(message, &sig_bytes, pub_key)?;
        if !valid {
            return Err(EngramError::Encryption(format!(
                "Snapshot {label} verification failed"
            )));
        }
        Ok(())
    }

    /// Authoritatively validate EOCD, ZIP64 metadata, and every central-directory
    /// header within bounded limits BEFORE constructing `ZipArchive::with_config`
    /// with `ArchiveOffset::Known(0)` (matching `zip 9.0.5` selection rules so the
    /// dependency cannot retry alternate EOCDs, detect a nonzero archive offset,
    /// allocate a ZIP64 extensible data sector, or traverse unbounded entries).
    fn open_zip_archive_strict<R: std::io::Read + std::io::Seek>(
        mut reader: R,
        max_entries: usize,
        max_cd_bytes: u64,
        deadline: std::time::Instant,
        label: &str,
    ) -> Result<zip::ZipArchive<R>> {
        let expected_entries =
            Self::preflight_zip_eocd(&mut reader, max_entries, max_cd_bytes, deadline, label)?;
        let config = zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(0),
        };
        let archive = zip::ZipArchive::with_config(config, reader)
            .map_err(|e| EngramError::Io(std::io::Error::other(e.to_string())))?;
        if archive.len() as u64 != expected_entries {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot {label} parser entry count ({}) disagreed with preflight ({})",
                archive.len(),
                expected_entries
            )));
        }
        Ok(archive)
    }

    /// Authoritatively parse the ZIP End-of-Central-Directory (and ZIP64 EOCD when
    /// triggered by `zip 9.0.5`'s `may_be_zip64` rules) AND walk every central
    /// directory header (`PK\x01\x02`) within `[cd_offset .. cd_offset + cd_size]`
    /// BEFORE `ZipArchive::with_config` allocates any entry table (R-5.3.3).
    ///
    /// Returns the verified exact entry count (`<= max_entries`).
    fn preflight_zip_eocd<R: std::io::Read + std::io::Seek>(
        reader: &mut R,
        max_entries: usize,
        max_cd_bytes: u64,
        deadline: std::time::Instant,
        label: &str,
    ) -> Result<u64> {
        use std::io::SeekFrom;

        if std::time::Instant::now() > deadline {
            return Err(EngramError::InvalidInput(
                "Snapshot archive processing exceeded execution time limit".to_string(),
            ));
        }

        let file_len = reader.seek(SeekFrom::End(0))?;
        if file_len < 22 {
            return Err(EngramError::Io(std::io::Error::other(format!(
                "Snapshot {label} is too small to be a valid ZIP archive"
            ))));
        }

        // Widen the tail scan window to a strict superset of `zip 9.0.5`'s
        // `min_eocd_position = file_len.saturating_sub(size_of::<Zip32CentralDirectoryEnd>() + 4 + 65_536)`
        // so we can reject ANY earlier eligible EOCD candidate within `zip 9.0.5`'s
        // full search window (eliminating alternate-EOCD retry paths under Known(0)).
        const ZIP905_EOCD_SEARCH_SUPERSET: u64 = 256 + 65_536;
        let window_len = file_len.min(ZIP905_EOCD_SEARCH_SUPERSET) as usize;
        let window_start = file_len - window_len as u64;
        reader.seek(SeekFrom::Start(window_start))?;
        let mut tail = vec![0u8; window_len];
        reader.read_exact(&mut tail)?;

        // Match `zip 9.0.5`'s backwards EOCD scan (`find_central_directory.rs`):
        // inspect the VERY FIRST `PK\x05\x06` from EOF and require its comment to
        // terminate strictly at EOF within the 65,557-byte ZIP32 EOCD limit.
        let mut first_sig_pos = None;
        for pos in (0..=tail.len() - 22).rev() {
            if &tail[pos..pos + 4] == b"PK\x05\x06" {
                first_sig_pos = Some(pos);
                break;
            }
        }
        let Some(pos) = first_sig_pos else {
            return Err(EngramError::Io(std::io::Error::other(format!(
                "Snapshot {label} does not contain a valid ZIP end-of-central-directory record"
            ))));
        };
        let comment_len = u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]) as usize;
        if pos + 22 + comment_len != tail.len() {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot {label} has ambiguous EOCD signature or trailing data after EOCD comment"
            )));
        }

        // B1: Reject ANY earlier `PK\x05\x06` inside `zip 9.0.5`'s full EOCD search
        // window that could be accepted by `find_central_directory_end(..., Known(0))`
        // if primary central-directory decoding failed (eliminates EOCD retry loops).
        for alt_pos in (0..pos).rev() {
            if &tail[alt_pos..alt_pos + 4] != b"PK\x05\x06" {
                continue;
            }
            if alt_pos + 22 > tail.len() {
                continue;
            }
            let alt_comment_len =
                u16::from_le_bytes([tail[alt_pos + 20], tail[alt_pos + 21]]) as usize;
            if alt_pos + 22 + alt_comment_len > tail.len() {
                continue;
            }
            let alt_abs = window_start + alt_pos as u64;
            let alt_entries = u16::from_le_bytes([tail[alt_pos + 10], tail[alt_pos + 11]]);
            let alt_cd_size = u32::from_le_bytes([
                tail[alt_pos + 12],
                tail[alt_pos + 13],
                tail[alt_pos + 14],
                tail[alt_pos + 15],
            ]);
            let alt_cd_off = u32::from_le_bytes([
                tail[alt_pos + 16],
                tail[alt_pos + 17],
                tail[alt_pos + 18],
                tail[alt_pos + 19],
            ]) as u64;
            let alt_may_be_zip64 = alt_entries == 0xFFFF
                || alt_cd_size == 0xFFFF_FFFF
                || alt_cd_off == u64::from(u32::MAX);

            let eligible_zip64 = if alt_may_be_zip64 && alt_abs >= 20 {
                reader.seek(SeekFrom::Start(alt_abs - 20))?;
                let mut sig = [0u8; 4];
                reader.read_exact(&mut sig)?;
                &sig == b"PK\x06\x07"
            } else {
                false
            };
            let eligible_empty_zip32 = alt_entries == 0 && alt_cd_off <= alt_abs;
            let eligible_nonempty_zip32 = if alt_entries > 0 && alt_cd_off + 4 <= alt_abs {
                reader.seek(SeekFrom::Start(alt_cd_off))?;
                let mut sig = [0u8; 4];
                reader.read_exact(&mut sig)?;
                &sig == b"PK\x01\x02"
            } else {
                false
            };

            if eligible_zip64 || eligible_empty_zip32 || eligible_nonempty_zip32 {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} contains multiple eligible EOCD candidates"
                )));
            }
        }

        let eocd = &tail[pos..pos + 22];
        let eocd_abs = window_start + pos as u64;
        let disk_num = u16::from_le_bytes([eocd[4], eocd[5]]);
        let cd_disk = u16::from_le_bytes([eocd[6], eocd[7]]);
        let disk_entries_32 = u16::from_le_bytes([eocd[8], eocd[9]]) as u64;
        let total_entries_32 = u16::from_le_bytes([eocd[10], eocd[11]]) as u64;
        let cd_size_32 = u32::from_le_bytes([eocd[12], eocd[13], eocd[14], eocd[15]]) as u64;
        let cd_offset_32 = u32::from_le_bytes([eocd[16], eocd[17], eocd[18], eocd[19]]) as u64;

        // Exact `Zip32CentralDirectoryEnd::may_be_zip64()` predicate in `zip 9.0.5`.
        let may_be_zip64 =
            total_entries_32 == 0xFFFF || cd_size_32 == 0xFFFF_FFFF || cd_offset_32 == 0xFFFF_FFFF;

        let mut locator_present = false;
        let mut loc = [0u8; 20];
        if eocd_abs >= 20 {
            reader.seek(SeekFrom::Start(eocd_abs - 20))?;
            reader.read_exact(&mut loc)?;
            locator_present = &loc[0..4] == b"PK\x06\x07";
        }

        let (total_entries, cd_size, cd_offset, expected_cd_end) = if may_be_zip64 {
            if !locator_present {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} has ZIP64 sentinel fields without an adjacent ZIP64 EOCD locator"
                )));
            }
            let locator_offset = eocd_abs - 20;
            let locator_cd_disk = u32::from_le_bytes([loc[4], loc[5], loc[6], loc[7]]);
            let z64_offset = u64::from_le_bytes([
                loc[8], loc[9], loc[10], loc[11], loc[12], loc[13], loc[14], loc[15],
            ]);
            let z64_total_disks = u32::from_le_bytes([loc[16], loc[17], loc[18], loc[19]]);
            if locator_cd_disk != 0 || z64_total_disks != 1 {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} ZIP64 locator must declare a single disk (disk=0, total_disks=1)"
                )));
            }
            // Require exact 56-byte ZIP64 EOCD immediately preceding the locator
            // (record_size == 44 -> zero ZIP64 extensible data sector allocation in zip 9.0.5).
            if z64_offset.checked_add(56) != Some(locator_offset) {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} ZIP64 EOCD record must be 56 bytes immediately preceding its locator"
                )));
            }
            reader.seek(SeekFrom::Start(z64_offset))?;
            let mut z64 = [0u8; 56];
            reader.read_exact(&mut z64)?;
            if &z64[0..4] != b"PK\x06\x06" {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} ZIP64 EOCD record signature is invalid"
                )));
            }
            let z64_record_size = u64::from_le_bytes([
                z64[4], z64[5], z64[6], z64[7], z64[8], z64[9], z64[10], z64[11],
            ]);
            if z64_record_size != 44 {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} ZIP64 EOCD record size ({z64_record_size}) with extensible data sector is unsupported"
                )));
            }
            let z64_disk_num = u32::from_le_bytes([z64[16], z64[17], z64[18], z64[19]]);
            let z64_cd_disk = u32::from_le_bytes([z64[20], z64[21], z64[22], z64[23]]);
            let z64_disk_entries = u64::from_le_bytes([
                z64[24], z64[25], z64[26], z64[27], z64[28], z64[29], z64[30], z64[31],
            ]);
            let z64_total_entries = u64::from_le_bytes([
                z64[32], z64[33], z64[34], z64[35], z64[36], z64[37], z64[38], z64[39],
            ]);
            let z64_cd_size = u64::from_le_bytes([
                z64[40], z64[41], z64[42], z64[43], z64[44], z64[45], z64[46], z64[47],
            ]);
            let z64_cd_offset = u64::from_le_bytes([
                z64[48], z64[49], z64[50], z64[51], z64[52], z64[53], z64[54], z64[55],
            ]);
            if z64_disk_num != 0 || z64_cd_disk != 0 || z64_disk_entries != z64_total_entries {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} multi-disk ZIP64 archives are unsupported"
                )));
            }
            (z64_total_entries, z64_cd_size, z64_cd_offset, z64_offset)
        } else {
            if locator_present {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} contains an unexpected ZIP64 locator without ZIP64 EOCD sentinel fields"
                )));
            }
            if disk_num != 0 || cd_disk != 0 || disk_entries_32 != total_entries_32 {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} multi-disk archives are unsupported"
                )));
            }
            (total_entries_32, cd_size_32, cd_offset_32, eocd_abs)
        };

        if std::time::Instant::now() > deadline {
            return Err(EngramError::InvalidInput(
                "Snapshot archive processing exceeded execution time limit".to_string(),
            ));
        }

        if total_entries > max_entries as u64 {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot {label} contains {} entries, exceeding maximum allowed {}",
                total_entries, max_entries
            )));
        }
        if cd_size > max_cd_bytes {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot {label} central directory size ({} bytes) exceeds maximum allowed {} bytes",
                cd_size, max_cd_bytes
            )));
        }
        // Contiguous central directory ending strictly at `expected_cd_end` guarantees
        // `archive_offset == 0` and zero hidden metadata between CD and EOCD/EOCD64.
        if cd_offset.checked_add(cd_size) != Some(expected_cd_end) {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot {label} central directory bounds do not align with EOCD (non-zero archive offset or gap disallowed)"
            )));
        }

        // Walk EVERY actual central-directory header (`PK\x01\x02`) within the bounded
        // `cd_size <= max_cd_bytes` slice BEFORE `ZipArchive::with_config` runs, proving
        // the exact traversed header count and actual central-directory byte size.
        if total_entries == 0 {
            if cd_size != 0 {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} declares 0 entries with non-zero central directory size ({cd_size})"
                )));
            }
        } else {
            let cd_len = usize::try_from(cd_size).map_err(|_| {
                EngramError::InvalidInput(format!(
                    "Snapshot {label} central directory size overflows usize"
                ))
            })?;
            reader.seek(SeekFrom::Start(cd_offset))?;
            let mut cd_bytes = vec![0u8; cd_len];
            reader.read_exact(&mut cd_bytes)?;

            let mut cursor = 0usize;
            for idx in 0..total_entries {
                if std::time::Instant::now() > deadline {
                    return Err(EngramError::InvalidInput(
                        "Snapshot archive processing exceeded execution time limit".to_string(),
                    ));
                }
                if cursor
                    .checked_add(46)
                    .is_none_or(|end| end > cd_bytes.len())
                {
                    return Err(EngramError::InvalidInput(format!(
                        "Snapshot {label} central directory entry {idx} is truncated"
                    )));
                }
                if &cd_bytes[cursor..cursor + 4] != b"PK\x01\x02" {
                    return Err(EngramError::InvalidInput(format!(
                        "Snapshot {label} central directory entry {idx} has invalid signature"
                    )));
                }
                let compressed_size_32 = u32::from_le_bytes([
                    cd_bytes[cursor + 20],
                    cd_bytes[cursor + 21],
                    cd_bytes[cursor + 22],
                    cd_bytes[cursor + 23],
                ]);
                let uncompressed_size_32 = u32::from_le_bytes([
                    cd_bytes[cursor + 24],
                    cd_bytes[cursor + 25],
                    cd_bytes[cursor + 26],
                    cd_bytes[cursor + 27],
                ]);
                let name_len =
                    u16::from_le_bytes([cd_bytes[cursor + 28], cd_bytes[cursor + 29]]) as usize;
                let extra_len =
                    u16::from_le_bytes([cd_bytes[cursor + 30], cd_bytes[cursor + 31]]) as usize;
                let entry_comment_len =
                    u16::from_le_bytes([cd_bytes[cursor + 32], cd_bytes[cursor + 33]]) as usize;
                let disk_start = u16::from_le_bytes([cd_bytes[cursor + 34], cd_bytes[cursor + 35]]);
                let local_hdr_off_32 = u32::from_le_bytes([
                    cd_bytes[cursor + 42],
                    cd_bytes[cursor + 43],
                    cd_bytes[cursor + 44],
                    cd_bytes[cursor + 45],
                ]);
                if disk_start != 0 {
                    return Err(EngramError::InvalidInput(format!(
                        "Snapshot {label} central directory entry {idx} references non-zero disk {disk_start}"
                    )));
                }
                let next = cursor
                    .checked_add(46)
                    .and_then(|v| v.checked_add(name_len))
                    .and_then(|v| v.checked_add(extra_len))
                    .and_then(|v| v.checked_add(entry_comment_len))
                    .ok_or_else(|| {
                        EngramError::InvalidInput(format!(
                            "Snapshot {label} central directory entry {idx} length overflow"
                        ))
                    })?;
                if next > cd_bytes.len() {
                    return Err(EngramError::InvalidInput(format!(
                        "Snapshot {label} central directory entry {idx} extends beyond declared directory size"
                    )));
                }

                // B2: Resolve effective local-header offset, including ZIP64 Extended
                // Information (`0x0001`) matching `zip 9.0.5` `zip64_extended_information.rs`.
                let effective_local_hdr_off = if local_hdr_off_32 == 0xFFFF_FFFF {
                    if !may_be_zip64 {
                        return Err(EngramError::InvalidInput(format!(
                            "Snapshot {label} entry {idx} uses ZIP64 local offset sentinel without ZIP64 EOCD"
                        )));
                    }
                    let extra_start = cursor + 46 + name_len;
                    let extra_slice = &cd_bytes[extra_start..extra_start + extra_len];
                    let mut ex_pos = 0usize;
                    let mut resolved_offset = None;
                    while ex_pos + 4 <= extra_slice.len() {
                        let header_id =
                            u16::from_le_bytes([extra_slice[ex_pos], extra_slice[ex_pos + 1]]);
                        let data_len =
                            u16::from_le_bytes([extra_slice[ex_pos + 2], extra_slice[ex_pos + 3]])
                                as usize;
                        ex_pos += 4;
                        if ex_pos
                            .checked_add(data_len)
                            .is_none_or(|e| e > extra_slice.len())
                        {
                            return Err(EngramError::InvalidInput(format!(
                                "Snapshot {label} entry {idx} extra field 0x{header_id:04x} is truncated"
                            )));
                        }
                        if header_id == 0x0001 {
                            let block = &extra_slice[ex_pos..ex_pos + data_len];
                            let mut off = 0usize;
                            if uncompressed_size_32 == 0xFFFF_FFFF {
                                if off + 8 > block.len() {
                                    return Err(EngramError::InvalidInput(format!(
                                        "Snapshot {label} entry {idx} ZIP64 extra field truncated (uncompressed size)"
                                    )));
                                }
                                off += 8;
                            }
                            if compressed_size_32 == 0xFFFF_FFFF {
                                if off + 8 > block.len() {
                                    return Err(EngramError::InvalidInput(format!(
                                        "Snapshot {label} entry {idx} ZIP64 extra field truncated (compressed size)"
                                    )));
                                }
                                off += 8;
                            }
                            if off + 8 > block.len() {
                                return Err(EngramError::InvalidInput(format!(
                                    "Snapshot {label} entry {idx} ZIP64 extra field truncated (local header offset)"
                                )));
                            }
                            resolved_offset = Some(u64::from_le_bytes([
                                block[off],
                                block[off + 1],
                                block[off + 2],
                                block[off + 3],
                                block[off + 4],
                                block[off + 5],
                                block[off + 6],
                                block[off + 7],
                            ]));
                        }
                        ex_pos += data_len;
                    }
                    resolved_offset.ok_or_else(|| {
                        EngramError::InvalidInput(format!(
                            "Snapshot {label} entry {idx} uses 0xFFFF_FFFF local offset without ZIP64 0x0001 extra field"
                        ))
                    })?
                } else {
                    u64::from(local_hdr_off_32)
                };

                if effective_local_hdr_off
                    .checked_add(30)
                    .is_none_or(|end| end > cd_offset)
                {
                    return Err(EngramError::InvalidInput(format!(
                        "Snapshot {label} entry {idx} local header offset ({effective_local_hdr_off}) exceeds central directory start ({cd_offset})"
                    )));
                }
                cursor = next;
            }
            if cursor != cd_bytes.len() {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} traversed central directory bytes ({cursor}) do not match declared size ({})",
                    cd_bytes.len()
                )));
            }
        }

        reader.seek(SeekFrom::Start(0))?;
        Ok(total_entries)
    }

    /// Validate ZIP archive structure, entry count, header consistency (rejecting duplicate
    /// central-directory names, local/central mismatches, and overlapping entries), entry path
    /// sanitization, fixed member allowlist (preventing unexpected files and Unicode/case
    /// collisions), regular-file mode, declared extraction bounds, and execution deadline
    /// before any decompression occurs (R-5.3.3, R-5.3.4, R-5.3.5).
    fn validate_zip_archive<R: std::io::Read + std::io::Seek>(
        archive: &mut zip::ZipArchive<R>,
        max_entries: usize,
        allowed_names: &[&str],
        deadline: std::time::Instant,
        label: &str,
    ) -> Result<Vec<String>> {
        if std::time::Instant::now() > deadline {
            return Err(EngramError::InvalidInput(
                "Snapshot archive processing exceeded execution time limit".to_string(),
            ));
        }
        if archive.len() > max_entries {
            return Err(EngramError::InvalidInput(format!(
                "Snapshot {label} contains {} entries, exceeding maximum allowed {}",
                archive.len(),
                max_entries
            )));
        }

        archive.validate_header_consistency().map_err(|e| {
            EngramError::InvalidInput(format!(
                "Snapshot {label} failed ZIP header consistency check: {e}"
            ))
        })?;

        let mut seen_folded = std::collections::HashSet::with_capacity(archive.len());
        let mut names = Vec::with_capacity(archive.len());
        let mut declared_total: u64 = 0;

        for i in 0..archive.len() {
            if std::time::Instant::now() > deadline {
                return Err(EngramError::InvalidInput(
                    "Snapshot archive processing exceeded execution time limit".to_string(),
                ));
            }
            let name = match archive.name_for_index(i) {
                Some(Ok(n)) => n.into_owned(),
                Some(Err(e)) => {
                    return Err(EngramError::InvalidInput(format!(
                        "zip entry {i} has an undecodable name: {e}"
                    )));
                }
                None => {
                    return Err(EngramError::InvalidInput(format!(
                        "zip entry {i} is missing from central directory"
                    )));
                }
            };
            sanitize_zip_entry(&name)?;

            if !seen_folded.insert(name.to_ascii_lowercase()) {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} contains duplicate or case-colliding entry '{name}'"
                )));
            }

            if !allowed_names.contains(&name.as_str()) {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} contains unexpected entry '{name}'"
                )));
            }

            let entry = archive.by_index_raw(i).map_err(|e| {
                EngramError::InvalidInput(format!(
                    "Snapshot {label} failed to inspect entry '{name}': {e}"
                ))
            })?;
            if entry.is_dir() || name.ends_with('/') {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} contains unexpected directory entry '{name}'"
                )));
            }
            if let Some(mode) = entry.unix_mode() {
                let ftype = mode & 0o170000;
                if ftype != 0 && ftype != 0o100000 {
                    return Err(EngramError::InvalidInput(format!(
                        "Snapshot {label} entry '{name}' is a symlink or unsupported special file"
                    )));
                }
            }
            let declared_size = entry.size();
            if declared_size > MAX_SNAPSHOT_ENTRY_BYTES {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot entry '{}' exceeds maximum allowed size of {} bytes (decompression bomb guard)",
                    name, MAX_SNAPSHOT_ENTRY_BYTES
                )));
            }
            declared_total = declared_total.saturating_add(declared_size);
            if declared_total > MAX_SNAPSHOT_TOTAL_EXTRACTED_BYTES {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot {label} declared total size exceeds maximum allowed {} bytes (decompression bomb guard)",
                    MAX_SNAPSHOT_TOTAL_EXTRACTED_BYTES
                )));
            }

            names.push(name);
        }

        Ok(names)
    }

    #[cfg(test)]
    fn read_entry_limited<R: std::io::Read>(
        reader: R,
        name: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        Self::read_entry_limited_with_deadline(reader, name, max_bytes, None)
    }

    /// Stream an archive entry in 64 KiB chunks, enforcing both the byte ceiling
    /// and execution deadline continuously during decompression (R-5.3.3).
    fn read_entry_limited_with_deadline<R: std::io::Read>(
        mut reader: R,
        name: &str,
        max_bytes: u64,
        deadline: Option<std::time::Instant>,
    ) -> Result<Vec<u8>> {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if let Some(dl) = deadline {
                if std::time::Instant::now() > dl {
                    return Err(EngramError::InvalidInput(
                        "Snapshot archive processing exceeded execution time limit".to_string(),
                    ));
                }
            }
            let n = reader.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            if (buffer.len() as u64).saturating_add(n as u64) > max_bytes {
                return Err(EngramError::InvalidInput(format!(
                    "Snapshot entry '{}' exceeds maximum allowed size of {} bytes (decompression bomb guard)",
                    name, max_bytes
                )));
            }
            buffer.extend_from_slice(&chunk[..n]);
        }
        Ok(buffer)
    }

    fn read_entry_budgeted<R: std::io::Read>(
        reader: R,
        name: &str,
        budget: &mut ExtractionBudget,
    ) -> Result<Vec<u8>> {
        budget.check_deadline()?;
        let limit = MAX_SNAPSHOT_ENTRY_BYTES.min(budget.remaining_bytes);
        let bytes =
            Self::read_entry_limited_with_deadline(reader, name, limit, Some(budget.deadline))?;
        budget.consume(bytes.len() as u64)?;
        budget.check_deadline()?;
        Ok(bytes)
    }

    fn read_entry_bytes<R: std::io::Read + std::io::Seek>(
        archive: &mut zip::ZipArchive<R>,
        name: &str,
        budget: &mut ExtractionBudget,
    ) -> Result<Vec<u8>> {
        let entry = archive.by_name(name).map_err(|e| {
            EngramError::Storage(format!("Missing archive entry '{}': {}", name, e))
        })?;
        Self::read_entry_budgeted(entry, name, budget)
    }

    fn read_optional_entry_bytes<R: std::io::Read + std::io::Seek>(
        archive: &mut zip::ZipArchive<R>,
        name: &str,
        budget: &mut ExtractionBudget,
    ) -> Result<Option<Vec<u8>>> {
        match archive.by_name(name) {
            Ok(entry) => Self::read_entry_budgeted(entry, name, budget).map(Some),
            Err(zip::result::ZipError::FileNotFound) => Ok(None),
            Err(e) => Err(EngramError::Io(std::io::Error::other(format!(
                "Failed to open archive entry '{}': {}",
                name, e
            )))),
        }
    }

    fn parse_json_bytes<T: serde::de::DeserializeOwned>(bytes: &[u8], name: &str) -> Result<T> {
        let json = std::str::from_utf8(bytes).map_err(|e| {
            EngramError::Storage(format!("Entry '{}' is not valid UTF-8: {}", name, e))
        })?;
        serde_json::from_str(json)
            .map_err(|e| EngramError::Storage(format!("Failed to parse {}: {}", name, e)))
    }

    /// Read and parse the manifest from an open archive under aggregate budgets.
    fn read_manifest<R: std::io::Read + std::io::Seek>(
        archive: &mut zip::ZipArchive<R>,
        budget: &mut ExtractionBudget,
    ) -> Result<SnapshotManifest> {
        let bytes =
            Self::read_entry_bytes(archive, "manifest.json", budget).map_err(|e| match e {
                EngramError::Storage(msg) if msg.contains("Missing archive entry") => {
                    EngramError::Storage("Snapshot archive missing manifest.json".to_string())
                }
                other => other,
            })?;
        Self::parse_json_bytes(&bytes, "manifest.json")
    }

    /// Decrypt `payload.enc` bytes and parse memories and edges fail-closed under aggregate budgets.
    fn decrypt_and_parse_inner(
        ciphertext: &[u8],
        key: &[u8; 32],
        declared_edge_count: usize,
        budget: &mut ExtractionBudget,
    ) -> Result<(Vec<Memory>, Vec<SnapshotEdge>)> {
        budget.check_deadline()?;
        let plaintext = decrypt_aes256(ciphertext, key)?;

        if plaintext.len() as u64 > MAX_SNAPSHOT_ENTRY_BYTES {
            return Err(EngramError::InvalidInput(format!(
                "Decrypted snapshot payload exceeds maximum allowed size of {} bytes",
                MAX_SNAPSHOT_ENTRY_BYTES
            )));
        }

        // The plaintext is itself a ZIP archive; preflight EOCD/ZIP64 + central
        // directory BEFORE `ZipArchive::with_config(Known(0))` allocates, then apply
        // full structural and resource controls.
        let cursor = std::io::Cursor::new(plaintext);
        let mut inner = Self::open_zip_archive_strict(
            cursor,
            MAX_SNAPSHOT_INNER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            budget.deadline,
            "inner archive",
        )?;
        let _ = Self::validate_zip_archive(
            &mut inner,
            MAX_SNAPSHOT_INNER_ENTRIES,
            ALLOWED_INNER_ENTRIES,
            budget.deadline,
            "inner archive",
        )?;

        let memories_bytes = Self::read_entry_bytes(&mut inner, "memories.json", budget)?;
        let memories: Vec<Memory> = Self::parse_json_bytes(&memories_bytes, "memories.json")?;
        let edges: Vec<SnapshotEdge> =
            match Self::read_optional_entry_bytes(&mut inner, "graph_edges.json", budget)? {
                Some(bytes) => Self::parse_json_bytes(&bytes, "graph_edges.json")?,
                None if declared_edge_count == 0 => Vec::new(),
                None => {
                    return Err(EngramError::Storage(format!(
                        "Snapshot manifest declares {} edges but inner graph_edges.json is missing",
                        declared_edge_count
                    )));
                }
            };

        Ok((memories, edges))
    }

    /// Resolve and normalize the target workspace for non-Isolate strategies.
    fn resolve_non_isolate_workspace(
        target_workspace: Option<&str>,
        memories: &[Memory],
    ) -> Result<String> {
        let raw = if let Some(ws) = target_workspace {
            ws.to_string()
        } else {
            memories
                .first()
                .map(|m| m.workspace.clone())
                .unwrap_or_else(|| "default".to_string())
        };
        crate::types::normalize_workspace(&raw)
            .map_err(|e| EngramError::InvalidInput(format!("Invalid target workspace: {e}")))
    }

    /// Allocate a collision-safe isolated workspace atomically inside the write transaction.
    fn allocate_isolated_workspace_in_tx(
        conn: &rusqlite::Connection,
        target_workspace: Option<&str>,
        manifest: &SnapshotManifest,
        memories: &[Memory],
    ) -> Result<String> {
        let ts = manifest.created_at.format("%Y%m%d%H%M%S").to_string();
        let raw_base = target_workspace
            .map(str::to_string)
            .or_else(|| memories.first().map(|m| m.workspace.clone()))
            .unwrap_or_else(|| "snapshot".to_string());
        let norm_base =
            crate::types::normalize_workspace(&raw_base).unwrap_or_else(|_| "snapshot".to_string());
        for _ in 0..8 {
            let unique = &uuid::Uuid::new_v4().simple().to_string()[..8];
            let suffix = format!("-snapshot-{ts}-{unique}"); // 33 ASCII chars
            let max_prefix = 64usize.saturating_sub(suffix.len());
            let mut prefix: String = norm_base.chars().take(max_prefix).collect();
            while prefix.ends_with('-') || prefix.ends_with('_') {
                prefix.pop();
            }
            if prefix.is_empty() {
                prefix = "ws".to_string();
            }
            let candidate = crate::types::normalize_workspace(&format!("{prefix}{suffix}"))
                .map_err(|e| {
                    EngramError::InvalidInput(format!("Invalid isolated workspace: {e}"))
                })?;
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE workspace = ?1 LIMIT 1)",
                    rusqlite::params![&candidate],
                    |row| row.get(0),
                )
                .map_err(EngramError::Database)?;
            if !exists {
                return Ok(candidate);
            }
        }
        Err(EngramError::Storage(
            "Unable to allocate a unique isolated workspace after 8 attempts".to_string(),
        ))
    }

    /// Compute DryRun result without modifying storage, matching scoped Merge dedup semantics.
    fn dry_run(storage: &Storage, memories: &[Memory], workspace: &str) -> Result<LoadResult> {
        use crate::storage::queries::{compute_content_hash, find_by_content_hash};

        let (would_load, would_skip) = storage.with_connection(|conn| {
            let mut would_load = 0usize;
            let mut would_skip = 0usize;
            let mut seen_in_snapshot: std::collections::HashSet<(String, String, Option<String>)> =
                std::collections::HashSet::new();

            for memory in memories {
                // Always recompute canonical hash from `memory.content` to match Merge.
                let hash = compute_content_hash(&memory.content);
                let scope_key = (
                    hash.clone(),
                    memory.scope.scope_type().to_string(),
                    memory.scope.scope_id().map(str::to_string),
                );
                if seen_in_snapshot.contains(&scope_key)
                    || find_by_content_hash(conn, &hash, &memory.scope, Some(workspace))?.is_some()
                {
                    would_skip += 1;
                } else {
                    seen_in_snapshot.insert(scope_key);
                    would_load += 1;
                }
            }
            Ok((would_load, would_skip))
        })?;

        Ok(LoadResult {
            strategy: LoadStrategy::DryRun,
            memories_loaded: would_load,
            memories_skipped: would_skip,
            entities_loaded: 0,
            edges_loaded: 0,
            target_workspace: workspace.to_string(),
            snapshot_origin: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::builder::SnapshotBuilder;
    use crate::storage::queries::create_memory;
    use crate::storage::Storage;
    use crate::types::{CreateMemoryInput, DedupMode, MemoryScope, MemoryTier, MemoryType};
    use tempfile::tempdir;

    fn make_storage() -> Storage {
        Storage::open_in_memory().expect("in-memory storage")
    }

    fn insert_test_memory(storage: &Storage, content: &str, workspace: &str) {
        storage
            .with_transaction(|conn| {
                let input = CreateMemoryInput {
                    content: content.to_string(),
                    memory_type: MemoryType::Note,
                    tags: vec!["test".to_string()],
                    metadata: Default::default(),
                    importance: Some(0.7),
                    scope: MemoryScope::Global,
                    workspace: Some(workspace.to_string()),
                    tier: MemoryTier::Permanent,
                    defer_embedding: false,
                    ttl_seconds: None,
                    dedup_mode: DedupMode::Allow,
                    dedup_threshold: None,
                    event_time: None,
                    event_duration_seconds: None,
                    trigger_pattern: None,
                    summary_of_id: None,
                    media_url: None,
                };
                create_memory(conn, &input)?;
                Ok(())
            })
            .expect("insert");
    }

    // ── C2: bounded entry reads (tiny injected limits, no large payloads) ───

    #[test]
    fn test_read_entry_limited_boundaries() {
        let limit = 64u64;
        let exact = std::io::Cursor::new(vec![b'a'; limit as usize]);
        let bytes = SnapshotLoader::read_entry_limited(exact, "exact.json", limit)
            .expect("payload exactly at the limit is accepted");
        assert_eq!(bytes.len() as u64, limit);

        let over = std::io::Cursor::new(vec![b'a'; limit as usize + 1]);
        let err = SnapshotLoader::read_entry_limited(over, "over.json", limit)
            .expect_err("payload one byte over the limit is refused");
        assert!(
            err.to_string().contains("decompression bomb guard"),
            "{err}"
        );
    }

    #[test]
    fn test_read_entry_limited_stops_reading_unbounded_stream() {
        // An endless reader must be cut at limit + 1 bytes, never drained.
        let endless = std::io::repeat(b'x');
        let err = SnapshotLoader::read_entry_limited(endless, "endless.json", 1024)
            .expect_err("unbounded stream refused");
        assert!(
            err.to_string().contains("exceeds maximum allowed size"),
            "{err}"
        );
    }

    // ── M5: sanitize_zip_entry tests ─────────────────────────────────────────

    #[test]
    fn test_sanitize_zip_entry_rejects_dotdot() {
        assert!(
            super::sanitize_zip_entry("../../../etc/passwd").is_err(),
            "path traversal with .. must be rejected"
        );
    }

    #[test]
    fn test_sanitize_zip_entry_rejects_dotdot_middle() {
        assert!(
            super::sanitize_zip_entry("foo/../../../etc/passwd").is_err(),
            "embedded .. must be rejected"
        );
    }

    #[test]
    fn test_sanitize_zip_entry_rejects_null_bytes() {
        assert!(
            super::sanitize_zip_entry("file\0name.json").is_err(),
            "null bytes in zip entry name must be rejected"
        );
    }

    #[test]
    fn test_sanitize_zip_entry_accepts_valid_names() {
        assert!(super::sanitize_zip_entry("memories.json").is_ok());
        assert!(super::sanitize_zip_entry("manifest.json").is_ok());
        assert!(super::sanitize_zip_entry("graph_edges.json").is_ok());
        assert!(super::sanitize_zip_entry("payload.enc").is_ok());
    }

    #[test]
    fn test_sanitize_zip_entry_rejects_empty() {
        assert!(
            super::sanitize_zip_entry("").is_err(),
            "empty zip entry name must be rejected"
        );
    }

    #[test]
    fn test_build_and_inspect() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("test.egm");

        let storage = make_storage();
        insert_test_memory(&storage, "Hello snapshot world", "test-ws");
        insert_test_memory(&storage, "Second memory entry", "test-ws");

        let manifest = SnapshotBuilder::new(storage)
            .workspace("test-ws")
            .description("Unit test snapshot")
            .build(&path)
            .expect("build");

        assert_eq!(manifest.memory_count, 2);
        assert!(!manifest.encrypted);
        assert!(!manifest.signed);

        let info = SnapshotLoader::inspect(&path).expect("inspect");
        assert_eq!(info.manifest.memory_count, 2);
        assert!(info.file_size_bytes > 0);
        assert!(info.files.contains(&"manifest.json".to_string()));
        assert!(info.files.contains(&"memories.json".to_string()));
    }

    #[test]
    fn test_load_merge_strategy() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("merge.egm");

        let src = make_storage();
        insert_test_memory(&src, "Mergeable memory", "src-ws");

        SnapshotBuilder::new(src)
            .workspace("src-ws")
            .build(&path)
            .expect("build");

        let dst = make_storage();
        let result =
            SnapshotLoader::load(&dst, &path, LoadStrategy::Merge, Some("dst-ws"), None, None)
                .expect("load");

        assert_eq!(result.memories_loaded, 1);
        assert_eq!(result.memories_skipped, 0);
        assert_eq!(result.target_workspace, "dst-ws");
    }

    #[test]
    fn test_load_enqueues_embedding_jobs_for_loaded_memories() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("enqueue.egm");
        let src = make_storage();
        insert_test_memory(&src, "Snapshot memory to embed", "default");
        SnapshotBuilder::new(src).build(&path).expect("build");

        let dst = make_storage();
        let result =
            SnapshotLoader::load(&dst, &path, LoadStrategy::Merge, None, None, None).expect("load");
        assert_eq!(result.memories_loaded, 1);

        // Loaded memories carry no embedding: each must have a pending job so
        // the background drain produces it (health: backlog, not degraded).
        let pending: i64 = dst
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM embedding_queue WHERE status = 'pending'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .expect("queue count");
        assert_eq!(pending, 1);
        let health = crate::storage::health_check_storage(&dst).expect("health");
        let embeddings = health
            .derived_indexes
            .iter()
            .find(|index| index.name == "embeddings")
            .expect("embeddings health");
        assert_eq!(
            embeddings.status,
            crate::storage::DerivedIndexStatus::Backlogged
        );
    }

    #[test]
    fn test_load_dry_run() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("dryrun.egm");

        let src = make_storage();
        insert_test_memory(&src, "DryRun memory A", "default");
        insert_test_memory(&src, "DryRun memory B", "default");

        SnapshotBuilder::new(src).build(&path).expect("build");

        let dst = make_storage();
        let result = SnapshotLoader::load(&dst, &path, LoadStrategy::DryRun, None, None, None)
            .expect("load");

        assert_eq!(result.strategy, LoadStrategy::DryRun);
        assert_eq!(result.memories_loaded, 2);
        assert_eq!(result.memories_skipped, 0);
    }

    #[test]
    fn test_encrypted_roundtrip() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("encrypted.egm");

        let key = [0xABu8; 32];

        let src = make_storage();
        insert_test_memory(&src, "Top secret memory", "secret-ws");

        SnapshotBuilder::new(src)
            .workspace("secret-ws")
            .build_encrypted(&path, &key)
            .expect("build_encrypted");

        let dst = make_storage();
        let result = SnapshotLoader::load(
            &dst,
            &path,
            LoadStrategy::Merge,
            Some("loaded-ws"),
            Some(&key),
            None,
        )
        .expect("load encrypted");

        assert_eq!(result.memories_loaded, 1);
    }

    #[test]
    fn test_encrypted_wrong_key_fails() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("encrypted_bad.egm");

        let key = [0x11u8; 32];
        let wrong_key = [0x22u8; 32];

        let src = make_storage();
        insert_test_memory(&src, "Encrypted content", "ws");

        SnapshotBuilder::new(src)
            .build_encrypted(&path, &key)
            .expect("build_encrypted");

        let dst = make_storage();
        let result = SnapshotLoader::load(
            &dst,
            &path,
            LoadStrategy::Merge,
            None,
            Some(&wrong_key),
            None,
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_load_replace_strategy() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("replace.egm");

        // Build snapshot with one memory
        let src = make_storage();
        insert_test_memory(&src, "Replace source memory", "replace-ws");
        SnapshotBuilder::new(src)
            .workspace("replace-ws")
            .build(&path)
            .expect("build");

        // Destination already has a memory in the same workspace
        let dst = make_storage();
        insert_test_memory(&dst, "Pre-existing memory", "replace-ws");

        let result = SnapshotLoader::load(
            &dst,
            &path,
            LoadStrategy::Replace,
            Some("replace-ws"),
            None,
            None,
        )
        .expect("load replace");

        assert_eq!(result.strategy, LoadStrategy::Replace);
        // The new memory from the snapshot should be loaded
        assert_eq!(result.memories_loaded, 1);
        assert_eq!(result.target_workspace, "replace-ws");

        // Verify old memory was cleared (soft-deleted) and new one exists
        dst.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE workspace = ? AND valid_to IS NULL",
                rusqlite::params!["replace-ws"],
                |row| row.get(0),
            )?;
            // Only the snapshot memory should be active
            assert_eq!(count, 1);
            Ok(())
        })
        .expect("count query");
    }

    #[test]
    fn test_load_isolate_strategy() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("isolate.egm");

        // Build snapshot
        let src = make_storage();
        insert_test_memory(&src, "Isolated memory A", "source-ws");
        insert_test_memory(&src, "Isolated memory B", "source-ws");
        SnapshotBuilder::new(src)
            .workspace("source-ws")
            .build(&path)
            .expect("build");

        let dst = make_storage();
        let result = SnapshotLoader::load(&dst, &path, LoadStrategy::Isolate, None, None, None)
            .expect("load isolate");

        assert_eq!(result.strategy, LoadStrategy::Isolate);
        assert_eq!(result.memories_loaded, 2);
        // Isolate creates a new workspace name — it should not be "source-ws"
        assert_ne!(result.target_workspace, "source-ws");
        // It should contain "snapshot" in the generated name
        assert!(result.target_workspace.contains("snapshot"));
    }

    #[test]
    fn test_signing_and_verification() {
        use crate::snapshot::crypto::{public_key_from_secret, verify_ed25519};

        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("signed.egm");
        let secret_key = [0x55u8; 32];
        let public_key = public_key_from_secret(&secret_key);

        let src = make_storage();
        insert_test_memory(&src, "Signed memory content", "signed-ws");

        let manifest = SnapshotBuilder::new(src)
            .workspace("signed-ws")
            .description("Signed snapshot test")
            .build_signed(&path, &secret_key)
            .expect("build_signed");

        assert!(manifest.signed);
        assert!(!manifest.encrypted);

        // Extract signature from archive and verify it
        let file = std::fs::File::open(&path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();

        // Read manifest JSON
        let manifest_json = {
            let mut entry = archive.by_name("manifest.json").unwrap();
            let mut s = String::new();
            std::io::Read::read_to_string(&mut entry, &mut s).unwrap();
            s
        };

        // Read signature
        let sig_hex = {
            let mut entry = archive.by_name("manifest.sig").unwrap();
            let mut s = String::new();
            std::io::Read::read_to_string(&mut entry, &mut s).unwrap();
            s
        };

        let sig_bytes = hex::decode(&sig_hex).expect("decode hex sig");
        let valid = verify_ed25519(manifest_json.as_bytes(), &sig_bytes, &public_key)
            .expect("verify_ed25519");
        assert!(valid, "signature should be valid");

        // Tamper: verification of different data should fail
        let tampered = format!("{}tampered", manifest_json);
        let invalid = verify_ed25519(tampered.as_bytes(), &sig_bytes, &public_key)
            .expect("verify_ed25519 tampered");
        assert!(!invalid, "tampered data should not verify");
    }

    #[test]
    fn preflight_zip_eocd_rejects_excessive_entries_and_zip64_before_zip_archive_alloc() {
        // 1. Standard 22-byte EOCD declaring 1000 entries (> 32) with no real CD payload.
        let mut std_eocd = vec![0u8; 22];
        std_eocd[0..4].copy_from_slice(b"PK\x05\x06");
        std_eocd[8..10].copy_from_slice(&1000u16.to_le_bytes());
        std_eocd[10..12].copy_from_slice(&1000u16.to_le_bytes());
        let mut cursor = std::io::Cursor::new(std_eocd);
        let err = SnapshotLoader::preflight_zip_eocd(
            &mut cursor,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            std::time::Instant::now() + std::time::Duration::from_secs(10),
            "outer archive",
        )
        .expect_err("EOCD declaring 1000 entries must be rejected pre-allocation");
        assert!(
            err.to_string().contains("1000 entries"),
            "unexpected error: {err}"
        );

        // 2. ZIP64 EOCD declaring 100_000 entries (> 32).
        let mut z64_buf = Vec::new();
        let z64_offset = 0u64;
        let mut z64 = [0u8; 56];
        z64[0..4].copy_from_slice(b"PK\x06\x06");
        z64[4..12].copy_from_slice(&44u64.to_le_bytes());
        z64[24..32].copy_from_slice(&100_000u64.to_le_bytes());
        z64[32..40].copy_from_slice(&100_000u64.to_le_bytes());
        z64[40..48].copy_from_slice(&1024u64.to_le_bytes());
        z64[48..56].copy_from_slice(&0u64.to_le_bytes());
        z64_buf.extend_from_slice(&z64);

        let mut loc = [0u8; 20];
        loc[0..4].copy_from_slice(b"PK\x06\x07");
        loc[8..16].copy_from_slice(&z64_offset.to_le_bytes());
        loc[16..20].copy_from_slice(&1u32.to_le_bytes());
        z64_buf.extend_from_slice(&loc);

        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(b"PK\x05\x06");
        eocd[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        z64_buf.extend_from_slice(&eocd);

        let mut z64_cursor = std::io::Cursor::new(z64_buf);
        let z64_err = SnapshotLoader::preflight_zip_eocd(
            &mut z64_cursor,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            std::time::Instant::now() + std::time::Duration::from_secs(10),
            "outer archive",
        )
        .expect_err("ZIP64 EOCD declaring 100_000 entries must be rejected pre-allocation");
        assert!(
            z64_err.to_string().contains("100000 entries"),
            "unexpected ZIP64 error: {z64_err}"
        );
    }

    #[test]
    fn read_entry_limited_with_deadline_aborts_immediately_on_expired_deadline() {
        let expired = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_millis(1))
            .unwrap_or_else(std::time::Instant::now);
        let err = SnapshotLoader::read_entry_limited_with_deadline(
            std::io::repeat(b'A'),
            "memories.json",
            MAX_SNAPSHOT_ENTRY_BYTES,
            Some(expired),
        )
        .expect_err("expired deadline must abort streamed read before exhausting byte budget");
        assert!(
            err.to_string().contains("execution time limit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn validate_zip_archive_rejects_unexpected_member_names_and_unicode_confusables() {
        use std::io::Write;
        let mut bytes = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            let opts = zip::write::SimpleFileOptions::default();
            // Unexpected entry (including Unicode confusable lookalike) must be rejected by allowlist.
            zw.start_file("mаnifest.json", opts).unwrap(); // Cyrillic 'а'
            zw.write_all(b"{}").unwrap();
            zw.finish().unwrap();
        }
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let err = SnapshotLoader::validate_zip_archive(
            &mut archive,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            ALLOWED_OUTER_ENTRIES,
            std::time::Instant::now() + std::time::Duration::from_secs(10),
            "outer archive",
        )
        .expect_err("unexpected or Unicode-confusable member name must be rejected");
        assert!(
            err.to_string().contains("unexpected entry"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn preflight_zip_eocd_enforces_parser_agreement_actual_cd_size_zip64_and_inner_limits() {
        use std::io::Write;

        let dl = std::time::Instant::now() + std::time::Duration::from_secs(10);

        // Build a valid 1-entry archive to mutate into adversarial structural variants.
        let mut valid_zip = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut valid_zip));
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("memories.json", opts).unwrap();
            zw.write_all(b"[]").unwrap();
            zw.finish().unwrap();
        }
        // Baseline valid archive passes strict preflight + ZipArchive::with_config(Known(0)).
        let ok_archive = SnapshotLoader::open_zip_archive_strict(
            std::io::Cursor::new(valid_zip.clone()),
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect("valid archive must pass strict preflight and parser agreement");
        assert_eq!(ok_archive.len(), 1);

        // 1. Trailing garbage after EOCD comment (and prepended bytes creating non-zero
        //    archive_offset) must be rejected so zip 9.0.5 cannot pick a different EOCD/offset.
        let mut with_trailing = valid_zip.clone();
        with_trailing.extend_from_slice(b"trailing-garbage");
        assert!(
            SnapshotLoader::preflight_zip_eocd(
                &mut std::io::Cursor::new(with_trailing),
                MAX_SNAPSHOT_OUTER_ENTRIES,
                MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
                dl,
                "outer archive",
            )
            .is_err(),
            "trailing garbage after EOCD comment must be rejected"
        );
        let mut with_prefix = b"PREPENDED_JUNK".to_vec();
        with_prefix.extend_from_slice(&valid_zip);
        assert!(
            SnapshotLoader::preflight_zip_eocd(
                &mut std::io::Cursor::new(with_prefix),
                MAX_SNAPSHOT_OUTER_ENTRIES,
                MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
                dl,
                "outer archive",
            )
            .is_err(),
            "prepended non-zero archive_offset must be rejected"
        );

        // 2. Discrepant declared `cd_size` vs actual traversed central-directory header length
        //    (e.g. declared cd_size shorter than actual 46+name+extra+comment or unconsumed bytes).
        let eocd_pos = valid_zip.len() - 22;
        let orig_cd_size =
            u32::from_le_bytes(valid_zip[eocd_pos + 12..eocd_pos + 16].try_into().unwrap());
        let orig_cd_off =
            u32::from_le_bytes(valid_zip[eocd_pos + 16..eocd_pos + 20].try_into().unwrap());
        let mut tampered_cd = valid_zip.clone();
        // Inflate entry's comment_len inside CDFH so traversed length exceeds declared cd_size.
        let cdfh_pos = orig_cd_off as usize;
        tampered_cd[cdfh_pos + 32..cdfh_pos + 34].copy_from_slice(&512u16.to_le_bytes());
        let err = SnapshotLoader::preflight_zip_eocd(
            &mut std::io::Cursor::new(tampered_cd),
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect_err("CD entry extending past declared cd_size must be rejected before ZipArchive");
        assert!(
            err.to_string().contains("beyond declared directory size"),
            "unexpected CD error: {err}"
        );
        assert!(orig_cd_size > 0);

        // 3. ZIP64 structural consistency: reject z64_total_disks == 0, non-zero z64_disk_num,
        //    oversized record_size > 44 (extensible data sector DoS), and stray locator on ZIP32.
        let build_z64 = |total_disks: u32, z64_disk: u32, record_size: u64, ext_pad: usize| {
            let mut buf = Vec::new();
            let z64_offset = 0u64;
            let mut z64 = [0u8; 56];
            z64[0..4].copy_from_slice(b"PK\x06\x06");
            z64[4..12].copy_from_slice(&record_size.to_le_bytes());
            z64[16..20].copy_from_slice(&z64_disk.to_le_bytes());
            z64[20..24].copy_from_slice(&0u32.to_le_bytes());
            z64[24..32].copy_from_slice(&0u64.to_le_bytes());
            z64[32..40].copy_from_slice(&0u64.to_le_bytes());
            z64[40..48].copy_from_slice(&0u64.to_le_bytes());
            z64[48..56].copy_from_slice(&0u64.to_le_bytes());
            buf.extend_from_slice(&z64);
            buf.resize(buf.len() + ext_pad, 0);
            let mut loc = [0u8; 20];
            loc[0..4].copy_from_slice(b"PK\x06\x07");
            loc[8..16].copy_from_slice(&z64_offset.to_le_bytes());
            loc[16..20].copy_from_slice(&total_disks.to_le_bytes());
            buf.extend_from_slice(&loc);
            let mut eocd = [0u8; 22];
            eocd[0..4].copy_from_slice(b"PK\x05\x06");
            eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
            buf.extend_from_slice(&eocd);
            buf
        };
        for (case, bytes) in [
            ("total_disks=0", build_z64(0, 0, 44, 0)),
            ("z64_disk=1", build_z64(1, 1, 44, 0)),
            ("extensible_sector", build_z64(1, 0, 60, 16)),
        ] {
            assert!(
                SnapshotLoader::preflight_zip_eocd(
                    &mut std::io::Cursor::new(bytes),
                    MAX_SNAPSHOT_OUTER_ENTRIES,
                    MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
                    dl,
                    "outer archive",
                )
                .is_err(),
                "invalid ZIP64 case '{case}' must be rejected"
            );
        }

        // Stray ZIP64 locator immediately before a non-ZIP64 EOCD must be rejected.
        let mut stray_loc = Vec::new();
        stray_loc.extend_from_slice(b"PK\x06\x07");
        stray_loc.extend_from_slice(&[0u8; 16]);
        let mut z32_eocd = [0u8; 22];
        z32_eocd[0..4].copy_from_slice(b"PK\x05\x06");
        stray_loc.extend_from_slice(&z32_eocd);
        assert!(
            SnapshotLoader::preflight_zip_eocd(
                &mut std::io::Cursor::new(stray_loc),
                MAX_SNAPSHOT_OUTER_ENTRIES,
                MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
                dl,
                "outer archive",
            )
            .is_err(),
            "stray ZIP64 locator without ZIP64 EOCD sentinels must be rejected"
        );

        // 4. Inner encrypted archive exceeding MAX_SNAPSHOT_INNER_ENTRIES (16) is rejected
        //    by preflight BEFORE inner ZipArchive allocation.
        let mut big_inner_zip = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut big_inner_zip));
            let opts = zip::write::SimpleFileOptions::default();
            for i in 0..=MAX_SNAPSHOT_INNER_ENTRIES {
                zw.start_file(format!("e{i}.json"), opts).unwrap();
                zw.write_all(b"{}").unwrap();
            }
            zw.finish().unwrap();
        }
        let enc_key = [0x42u8; 32];
        let ciphertext = crate::snapshot::crypto::encrypt_aes256(&big_inner_zip, &enc_key).unwrap();
        let mut budget = ExtractionBudget::new(
            MAX_SNAPSHOT_TOTAL_EXTRACTED_BYTES,
            MAX_SNAPSHOT_EXECUTION_TIMEOUT,
        );
        let inner_err =
            SnapshotLoader::decrypt_and_parse_inner(&ciphertext, &enc_key, 0, &mut budget)
                .expect_err("inner archive exceeding 16 entries must be rejected by preflight");
        assert!(
            inner_err.to_string().contains("inner archive")
                && inner_err
                    .to_string()
                    .contains("exceeding maximum allowed 16"),
            "unexpected inner archive error: {inner_err}"
        );

        // 5. B1 regression: polyglot archive with an earlier oversized EOCD (> 32 entries)
        //    followed by a final primary EOCD whose CD entry has a malformed known extra
        //    field (`0x0001` truncated). Preflight MUST reject the multiple eligible EOCDs
        //    before `ZipArchive::with_config` can fail primary CD decoding and retry earlier!
        let mut earlier_oversized = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut earlier_oversized));
            let opts = zip::write::SimpleFileOptions::default();
            for i in 0..=MAX_SNAPSHOT_OUTER_ENTRIES {
                zw.start_file(format!("f{i}.txt"), opts).unwrap();
                zw.write_all(b"x").unwrap();
            }
            zw.finish().unwrap();
        }
        let primary_cd_offset = earlier_oversized.len() as u32;
        let mut polyglot = earlier_oversized;
        let mut cdfh = vec![0u8; 46];
        cdfh[0..4].copy_from_slice(b"PK\x01\x02");
        let name = b"manifest.json";
        // Truncated 0x0001 ZIP64 extra field claiming 0 bytes when uncompressed_size is sentinel
        // (guaranteed to fail `zip 9.0.5` extra_field decoding and trigger retry if allowed!).
        let bad_extra = [0x01u8, 0x00, 0x00, 0x00];
        cdfh[24..28].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        cdfh[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
        cdfh[30..32].copy_from_slice(&(bad_extra.len() as u16).to_le_bytes());
        cdfh[42..46].copy_from_slice(&0u32.to_le_bytes());
        polyglot.extend_from_slice(&cdfh);
        polyglot.extend_from_slice(name);
        polyglot.extend_from_slice(&bad_extra);
        let primary_cd_size = (46 + name.len() + bad_extra.len()) as u32;
        let mut final_eocd = [0u8; 22];
        final_eocd[0..4].copy_from_slice(b"PK\x05\x06");
        final_eocd[8..10].copy_from_slice(&1u16.to_le_bytes());
        final_eocd[10..12].copy_from_slice(&1u16.to_le_bytes());
        final_eocd[12..16].copy_from_slice(&primary_cd_size.to_le_bytes());
        final_eocd[16..20].copy_from_slice(&primary_cd_offset.to_le_bytes());
        polyglot.extend_from_slice(&final_eocd);

        let poly_err = SnapshotLoader::open_zip_archive_strict(
            std::io::Cursor::new(polyglot),
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect_err("multi-EOCD polyglot archive must be rejected before ZipArchive retries");
        assert!(
            poly_err
                .to_string()
                .contains("multiple eligible EOCD candidates"),
            "unexpected polyglot error: {poly_err}"
        );

        // 6. B2 regression: ZIP64 entry with `local_header_offset == 0xFFFF_FFFF` must
        //    resolve the `0x0001` ZIP64 Extended Information extra field and reject both
        //    out-of-bounds 64-bit offsets and missing `0x0001` blocks.
        let build_z64_local_off = |extra_bytes: &[u8]| {
            let mut buf = vec![0u8; 64]; // dummy local-header area
            let cd_off = buf.len() as u64;
            let mut h = vec![0u8; 46];
            h[0..4].copy_from_slice(b"PK\x01\x02");
            let nm = b"manifest.json";
            h[28..30].copy_from_slice(&(nm.len() as u16).to_le_bytes());
            h[30..32].copy_from_slice(&(extra_bytes.len() as u16).to_le_bytes());
            h[42..46].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            buf.extend_from_slice(&h);
            buf.extend_from_slice(nm);
            buf.extend_from_slice(extra_bytes);
            let cd_sz = (46 + nm.len() + extra_bytes.len()) as u64;

            let z64_off = buf.len() as u64;
            let mut z64 = [0u8; 56];
            z64[0..4].copy_from_slice(b"PK\x06\x06");
            z64[4..12].copy_from_slice(&44u64.to_le_bytes());
            z64[24..32].copy_from_slice(&1u64.to_le_bytes());
            z64[32..40].copy_from_slice(&1u64.to_le_bytes());
            z64[40..48].copy_from_slice(&cd_sz.to_le_bytes());
            z64[48..56].copy_from_slice(&cd_off.to_le_bytes());
            buf.extend_from_slice(&z64);

            let mut loc = [0u8; 20];
            loc[0..4].copy_from_slice(b"PK\x06\x07");
            loc[8..16].copy_from_slice(&z64_off.to_le_bytes());
            loc[16..20].copy_from_slice(&1u32.to_le_bytes());
            buf.extend_from_slice(&loc);

            let mut eocd = [0u8; 22];
            eocd[0..4].copy_from_slice(b"PK\x05\x06");
            eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
            buf.extend_from_slice(&eocd);
            buf
        };

        // Missing 0x0001 extra field for 0xFFFF_FFFF local offset.
        assert!(
            SnapshotLoader::preflight_zip_eocd(
                &mut std::io::Cursor::new(build_z64_local_off(&[])),
                MAX_SNAPSHOT_OUTER_ENTRIES,
                MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
                dl,
                "outer archive",
            )
            .is_err(),
            "missing ZIP64 0x0001 local-offset extra field must be rejected"
        );
        // 0x0001 extra field declaring out-of-bounds 64-bit local offset (999 >= cd_offset=64).
        let mut oob_extra = Vec::new();
        oob_extra.extend_from_slice(&0x0001u16.to_le_bytes());
        oob_extra.extend_from_slice(&8u16.to_le_bytes());
        oob_extra.extend_from_slice(&999u64.to_le_bytes());
        let oob_err = SnapshotLoader::preflight_zip_eocd(
            &mut std::io::Cursor::new(build_z64_local_off(&oob_extra)),
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect_err("out-of-bounds 64-bit ZIP64 local offset must be rejected");
        assert!(
            oob_err.to_string().contains("local header offset (999)"),
            "unexpected ZIP64 local-offset error: {oob_err}"
        );

        // 7. B1 read-error fail-closed regressions: an I/O failure during EITHER
        //    alternate-EOCD 4-byte signature probe (ZIP32 `PK\x01\x02` or ZIP64
        //    locator `PK\x06\x07`) must propagate as Err (never be swallowed as false).
        //    Each fixture uses a valid 0-entry primary EOCD at EOF and is first
        //    verified as `Ok(0)` without injected failure so swallowing the probe
        //    error would provably turn the result into `Ok(0)`.
        struct FailOnExactReadReader {
            inner: std::io::Cursor<Vec<u8>>,
            tail_len: usize,
            fail_offset: u64,
            fail_len: usize,
            err_msg: &'static str,
            initial_tail_read_seen: bool,
            probe_failed: bool,
        }
        impl std::io::Read for FailOnExactReadReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.initial_tail_read_seen && buf.len() == self.tail_len {
                    self.initial_tail_read_seen = true;
                    return self.inner.read(buf);
                }
                if self.initial_tail_read_seen
                    && buf.len() == self.fail_len
                    && self.inner.position() == self.fail_offset
                {
                    self.probe_failed = true;
                    return Err(std::io::Error::other(self.err_msg));
                }
                self.inner.read(buf)
            }
        }
        impl std::io::Seek for FailOnExactReadReader {
            fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
                self.inner.seek(pos)
            }
        }

        // 7a. ZIP32 non-empty central-directory signature probe (`PK\x01\x02` at alt_cd_off = 12).
        let mut probe_zip32_buf = vec![0u8; 64];
        let mut alt_zip32_eocd = [0u8; 22];
        alt_zip32_eocd[0..4].copy_from_slice(b"PK\x05\x06");
        alt_zip32_eocd[8..10].copy_from_slice(&1u16.to_le_bytes());
        alt_zip32_eocd[10..12].copy_from_slice(&1u16.to_le_bytes());
        alt_zip32_eocd[12..16].copy_from_slice(&46u32.to_le_bytes());
        alt_zip32_eocd[16..20].copy_from_slice(&12u32.to_le_bytes());
        probe_zip32_buf.extend_from_slice(&alt_zip32_eocd);
        let prim_zip32_off = probe_zip32_buf.len() as u32;
        let mut prim_zip32_eocd = [0u8; 22];
        prim_zip32_eocd[0..4].copy_from_slice(b"PK\x05\x06");
        prim_zip32_eocd[16..20].copy_from_slice(&prim_zip32_off.to_le_bytes());
        probe_zip32_buf.extend_from_slice(&prim_zip32_eocd);

        // Control check: without injected failure, the non-matching bytes at offset 12
        // make the alternate EOCD ineligible and the valid 0-entry primary EOCD succeeds.
        let mut control_zip32 = std::io::Cursor::new(probe_zip32_buf.clone());
        let control_zip32_entries = SnapshotLoader::preflight_zip_eocd(
            &mut control_zip32,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect("control ZIP32 probe fixture without I/O failure must pass");
        assert_eq!(control_zip32_entries, 0);

        let zip32_tail_len = probe_zip32_buf.len();
        let mut failing_zip32 = FailOnExactReadReader {
            inner: std::io::Cursor::new(probe_zip32_buf),
            tail_len: zip32_tail_len,
            fail_offset: 12,
            fail_len: 4,
            err_msg: "injected ZIP32 probe I/O failure",
            initial_tail_read_seen: false,
            probe_failed: false,
        };
        let zip32_io_err = SnapshotLoader::preflight_zip_eocd(
            &mut failing_zip32,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect_err("I/O error during ZIP32 alternate-EOCD signature probe must fail closed");
        assert!(
            failing_zip32.initial_tail_read_seen,
            "initial EOCD tail read must succeed before ZIP32 signature probe"
        );
        assert!(
            failing_zip32.probe_failed,
            "ZIP32 4-byte signature probe at alt_cd_off=12 must execute"
        );
        assert!(
            zip32_io_err
                .to_string()
                .contains("injected ZIP32 probe I/O failure"),
            "unexpected ZIP32 probe I/O error: {zip32_io_err}"
        );

        // 7b. ZIP64 locator signature probe (`PK\x06\x07` at alt_abs - 20 = 44).
        let mut probe_zip64_buf = vec![0u8; 64];
        let mut alt_zip64_eocd = [0u8; 22];
        alt_zip64_eocd[0..4].copy_from_slice(b"PK\x05\x06");
        alt_zip64_eocd[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        alt_zip64_eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        alt_zip64_eocd[12..16].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        alt_zip64_eocd[16..20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        probe_zip64_buf.extend_from_slice(&alt_zip64_eocd);
        let prim_zip64_off = probe_zip64_buf.len() as u32;
        let mut prim_zip64_eocd = [0u8; 22];
        prim_zip64_eocd[0..4].copy_from_slice(b"PK\x05\x06");
        prim_zip64_eocd[16..20].copy_from_slice(&prim_zip64_off.to_le_bytes());
        probe_zip64_buf.extend_from_slice(&prim_zip64_eocd);

        // Control check: without injected failure, non-matching bytes at offset 44
        // skip the ZIP64 alternate EOCD and the valid 0-entry primary EOCD succeeds.
        let mut control_zip64 = std::io::Cursor::new(probe_zip64_buf.clone());
        let control_zip64_entries = SnapshotLoader::preflight_zip_eocd(
            &mut control_zip64,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect("control ZIP64 probe fixture without I/O failure must pass");
        assert_eq!(control_zip64_entries, 0);

        let zip64_tail_len = probe_zip64_buf.len();
        let mut failing_zip64 = FailOnExactReadReader {
            inner: std::io::Cursor::new(probe_zip64_buf),
            tail_len: zip64_tail_len,
            fail_offset: 44,
            fail_len: 4,
            err_msg: "injected ZIP64 probe I/O failure",
            initial_tail_read_seen: false,
            probe_failed: false,
        };
        let zip64_io_err = SnapshotLoader::preflight_zip_eocd(
            &mut failing_zip64,
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect_err("I/O error during ZIP64 alternate-EOCD locator probe must fail closed");
        assert!(
            failing_zip64.initial_tail_read_seen,
            "initial EOCD tail read must succeed before ZIP64 locator probe"
        );
        assert!(
            failing_zip64.probe_failed,
            "ZIP64 4-byte locator probe at alt_abs-20=44 must execute"
        );
        assert!(
            zip64_io_err
                .to_string()
                .contains("injected ZIP64 probe I/O failure"),
            "unexpected ZIP64 probe I/O error: {zip64_io_err}"
        );

        // 8. B2 positive boundary regression: combined uncompressed + compressed +
        //    local_header_offset sentinels with exact `local_off + 30 == cd_offset`
        //    must pass, while `local_off + 30 == cd_offset + 1` must fail.
        let build_z64_combined = |local_off_64: u64| {
            let mut buf = vec![0u8; 64];
            let cd_off = buf.len() as u64; // 64
            let mut extra = Vec::new();
            extra.extend_from_slice(&0x0001u16.to_le_bytes());
            extra.extend_from_slice(&24u16.to_le_bytes());
            extra.extend_from_slice(&128u64.to_le_bytes()); // uncompressed_size
            extra.extend_from_slice(&64u64.to_le_bytes()); // compressed_size
            extra.extend_from_slice(&local_off_64.to_le_bytes()); // local_header_offset

            let mut h = vec![0u8; 46];
            h[0..4].copy_from_slice(b"PK\x01\x02");
            let nm = b"manifest.json";
            h[20..24].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // compressed sentinel
            h[24..28].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // uncompressed sentinel
            h[28..30].copy_from_slice(&(nm.len() as u16).to_le_bytes());
            h[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
            h[42..46].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // local offset sentinel
            buf.extend_from_slice(&h);
            buf.extend_from_slice(nm);
            buf.extend_from_slice(&extra);
            let cd_sz = (46 + nm.len() + extra.len()) as u64;

            let z64_off = buf.len() as u64;
            let mut z64 = [0u8; 56];
            z64[0..4].copy_from_slice(b"PK\x06\x06");
            z64[4..12].copy_from_slice(&44u64.to_le_bytes());
            z64[24..32].copy_from_slice(&1u64.to_le_bytes());
            z64[32..40].copy_from_slice(&1u64.to_le_bytes());
            z64[40..48].copy_from_slice(&cd_sz.to_le_bytes());
            z64[48..56].copy_from_slice(&cd_off.to_le_bytes());
            buf.extend_from_slice(&z64);

            let mut loc = [0u8; 20];
            loc[0..4].copy_from_slice(b"PK\x06\x07");
            loc[8..16].copy_from_slice(&z64_off.to_le_bytes());
            loc[16..20].copy_from_slice(&1u32.to_le_bytes());
            buf.extend_from_slice(&loc);

            let mut eocd = [0u8; 22];
            eocd[0..4].copy_from_slice(b"PK\x05\x06");
            eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
            buf.extend_from_slice(&eocd);
            buf
        };

        // Exact boundary: 34 + 30 == 64 (cd_offset) must pass.
        let exact_ok = SnapshotLoader::preflight_zip_eocd(
            &mut std::io::Cursor::new(build_z64_combined(34)),
            MAX_SNAPSHOT_OUTER_ENTRIES,
            MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
            dl,
            "outer archive",
        )
        .expect("combined ZIP64 sentinels at exact local_off + 30 == cd_offset must pass");
        assert_eq!(exact_ok, 1);

        // One byte past boundary: 35 + 30 == 65 > 64 must fail.
        assert!(
            SnapshotLoader::preflight_zip_eocd(
                &mut std::io::Cursor::new(build_z64_combined(35)),
                MAX_SNAPSHOT_OUTER_ENTRIES,
                MAX_SNAPSHOT_CENTRAL_DIR_BYTES,
                dl,
                "outer archive",
            )
            .is_err(),
            "combined ZIP64 sentinels at local_off + 30 > cd_offset must fail"
        );
    }
}
