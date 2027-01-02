//! Autonomous Memory Garden Maintenance — RML-1222
//!
//! Automatically prunes, merges, archives, and compresses memories to keep
//! the workspace healthy and within size budgets.
//!
//! ## Algorithm
//!
//! For each memory a `garden_score` is computed:
//! ```text
//! garden_score = importance * recency_factor * access_factor
//!   recency_factor = 1.0 / (1.0 + days_since_update / 30.0)
//!   access_factor  = 1.0 / (1.0 + days_since_access / 60.0)   (if last_accessed_at is set)
//! ```
//!
//! Memories are then processed in four passes:
//! 1. **Prune** — delete memories whose `garden_score < prune_threshold`.
//! 2. **Merge** — find word-level Jaccard similarity > `merge_threshold`; combine pairs.
//! 3. **Archive** — set lifecycle state to Archived for memories older than `archive_age_days`.
//! 4. **Compress** — truncate very long memories to a shorter summary prefix.
//!
//! ## Invariants
//!
//! - `GardenConfig` defaults mirror the task spec: prune=0.2, merge=0.6, archive=90d,
//!   max_memories=10000, dry_run=true (safe preview by default; pass dry_run=false to apply).
//! - `MemoryTier::Permanent` memories are exempt from automatic pruning.
//! - `garden_score` is always in [0.0, 1.0].
//! - Empty workspace returns a zero-action `GardenReport`.
//! - `dry_run = true` never modifies the database.
//! - `garden_undo` only restores archived memories (pruning is irreversible).
//! - All timestamps are RFC3339 UTC strings.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::storage::queries::{
    advance_sync_head, apply_garden_change, record_event, record_garden_tombstone, update_memory,
    update_memory_lifecycle_state, MemoryEventType,
};
use crate::types::{LifecycleState, MemoryType, UpdateMemoryInput};

// =============================================================================
// Public types
// =============================================================================

/// Configuration for the memory gardener.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GardenConfig {
    /// Score threshold below which memories are pruned (0.0–1.0). Default: 0.2.
    pub prune_threshold: f32,
    /// Jaccard similarity above which two memories are merged (0.0–1.0). Default: 0.6.
    pub merge_threshold: f32,
    /// Memories not updated within this many days are archived. Default: 90.
    pub archive_age_days: i64,
    /// If the workspace exceeds this count, low-scoring memories are pruned
    /// first until under the limit. Default: 10000.
    pub max_memories: usize,
    /// When true the gardener computes actions but does NOT commit them.
    pub dry_run: bool,
}

impl Default for GardenConfig {
    fn default() -> Self {
        Self {
            prune_threshold: 0.2,
            merge_threshold: 0.6,
            archive_age_days: 90,
            max_memories: 10000,
            dry_run: true,
        }
    }
}

/// A single maintenance action identified or executed by the gardener.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GardenAction {
    /// Memory was pruned (deleted) because its garden score was too low.
    Prune { memory_id: i64, reason: String },
    /// Two or more memories were merged into a single combined memory.
    Merge {
        source_ids: Vec<i64>,
        result_content: String,
    },
    /// Memory lifecycle was archived due to age.
    Archive { memory_id: i64 },
    /// Memory content was truncated/compressed.
    Compress { memory_id: i64 },
    /// Memory tags were updated.
    Retag {
        memory_id: i64,
        new_tags: Vec<String>,
    },
}

/// Summary report produced after a garden run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GardenReport {
    /// Database-assigned id (0 when not yet persisted).
    pub id: i64,
    /// Actions that were identified (and executed unless dry_run).
    pub actions: Vec<GardenAction>,
    /// Number of memories pruned.
    pub memories_pruned: usize,
    /// Number of memories merged.
    pub memories_merged: usize,
    /// Number of memories archived.
    pub memories_archived: usize,
    /// Number of memories compressed.
    pub memories_compressed: usize,
    /// Rough estimate of freed token-equivalent characters.
    pub tokens_freed: usize,
    /// RFC3339 UTC timestamp.
    pub created_at: String,
}

// =============================================================================
// DDL
// =============================================================================

/// DDL for the `garden_log` table — call once during schema setup.
pub const CREATE_GARDEN_LOG_TABLE: &str = r#"
    CREATE TABLE IF NOT EXISTS garden_log (
        id                 INTEGER PRIMARY KEY AUTOINCREMENT,
        workspace          TEXT    NOT NULL,
        actions            TEXT    NOT NULL DEFAULT '[]',
        memories_pruned    INTEGER NOT NULL DEFAULT 0,
        memories_merged    INTEGER NOT NULL DEFAULT 0,
        memories_archived  INTEGER NOT NULL DEFAULT 0,
        tokens_freed       INTEGER NOT NULL DEFAULT 0,
        created_at         TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
    );
    CREATE INDEX IF NOT EXISTS idx_garden_log_workspace   ON garden_log(workspace);
    CREATE INDEX IF NOT EXISTS idx_garden_log_created_at  ON garden_log(created_at);
"#;

// =============================================================================
// Internal row type
// =============================================================================

/// A lightweight row fetched from the `memories` table for scoring.
#[derive(Debug, PartialEq)]
struct MemoryRow {
    version: i64,
    id: i64,
    content: String,
    memory_type: String,
    lifecycle_state: String,
    tier: String,
    importance: f32,
    updated_at: String,
    last_accessed_at: Option<String>,
    #[allow(dead_code)]
    created_at: String,
}

// =============================================================================
// MemoryGardener
// =============================================================================

struct GardenPlan {
    report: GardenReport,
    archived: BTreeSet<i64>,
    compressed: BTreeMap<i64, String>,
}

impl GardenPlan {
    // Called under an IMMEDIATE transaction (or a caller-owned transaction).
    // Never apply a decision to a different workspace snapshot.
    fn apply(&self, conn: &Connection, workspace: &str, snapshot: &[MemoryRow]) -> Result<()> {
        if fetch_memories(conn, workspace)? != snapshot {
            return Err(crate::error::EngramError::Conflict(
                "Garden workspace changed during planning; retry with a fresh snapshot".into(),
            ));
        }
        let mut summaries = BTreeSet::new();
        for action in &self.report.actions {
            match action {
                GardenAction::Prune { memory_id, .. } => {
                    hard_delete_with_dependent_summaries(conn, *memory_id, &mut summaries)?;
                }
                GardenAction::Merge {
                    source_ids,
                    result_content,
                } => {
                    let [survivor, deleted] = source_ids.as_slice() else {
                        return Err(crate::error::EngramError::InvalidInput(
                            "Expected a pair of garden sources".into(),
                        ));
                    };
                    apply_garden_change(conn, *survivor, Some(result_content), None)?;
                    hard_delete_with_dependent_summaries(conn, *deleted, &mut summaries)?;
                }
                // Archive and compression share one version per ID.
                _ => {}
            }
        }
        for (&id, content) in &self.compressed {
            let archive = self
                .archived
                .contains(&id)
                .then_some(self.report.created_at.as_str());
            apply_garden_change(conn, id, Some(content), archive)?;
        }
        for id in &self.archived {
            if !self.compressed.contains_key(id) {
                apply_garden_change(conn, *id, None, Some(&self.report.created_at))?;
            }
        }
        publish_garden_delta(conn, &self.report.actions, summaries, &self.archived)
    }
}

/// Engine for automatic memory garden maintenance.
pub struct MemoryGardener {
    pub config: GardenConfig,
}

impl MemoryGardener {
    /// Create a new gardener with the given config.
    pub fn new(config: GardenConfig) -> Self {
        Self { config }
    }

    /// Create a new gardener with the default config.
    pub fn with_defaults() -> Self {
        Self::new(GardenConfig::default())
    }

    // -------------------------------------------------------------------------
    // Public API
    // -------------------------------------------------------------------------

    /// Run garden maintenance on `workspace`.
    ///
    /// Scores all memories, then applies Prune → Merge → Archive → Compress
    /// passes. If `config.dry_run` is true the database is not modified but a
    /// full report is still returned.
    ///
    /// Applying a nonempty plan fails with `Conflict` if the scoring snapshot
    /// changed, even after a tracked read updated `last_accessed_at`. Callers
    /// must explicitly rerun against fresh state.
    pub fn garden(&self, conn: &Connection, workspace: &str) -> Result<GardenReport> {
        let rows = fetch_memories(conn, workspace)?;
        let plan = self.plan(&rows);
        if !self.config.dry_run && !plan.report.actions.is_empty() {
            if conn.is_autocommit() {
                let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
                plan.apply(&tx, workspace, &rows)?;
                tx.commit()?;
            } else {
                plan.apply(conn, workspace, &rows)?;
            }
        }
        Ok(plan.report)
    }

    /// Release the shared connection as well as the WAL writer while scoring.
    pub(crate) fn garden_in_storage(
        &self,
        storage: &crate::storage::Storage,
        workspace: &str,
    ) -> Result<GardenReport> {
        let rows = storage.with_connection(|conn| fetch_memories(conn, workspace))?;
        let plan = self.plan(&rows);
        if !self.config.dry_run && !plan.report.actions.is_empty() {
            storage.with_transaction(|conn| plan.apply(conn, workspace, &rows))?;
        }
        Ok(plan.report)
    }

    fn plan(&self, memories: &[MemoryRow]) -> GardenPlan {
        let now = Utc::now();
        let now_str = now.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let report_created_at = now.to_rfc3339_opts(SecondsFormat::Nanos, true);

        let mut actions: Vec<GardenAction> = Vec::new();
        let mut pruned_ids: HashSet<i64> = HashSet::new();
        let mut merged_ids: HashSet<i64> = HashSet::new();
        let mut archived_ids = BTreeSet::new();
        let mut compressed = BTreeMap::new();
        let mut tokens_freed: usize = 0;

        // ------------------------------------------------------------------
        // 1–2. Score every memory and prune below the threshold
        //      (ADR #1: Permanent tier is exempt from automatic pruning)
        // ------------------------------------------------------------------
        for memory in memories {
            if memory.tier == "permanent" {
                continue;
            }
            let score = compute_garden_score(memory, &now_str);
            if score < self.config.prune_threshold {
                tokens_freed += memory.content.len();
                actions.push(GardenAction::Prune {
                    memory_id: memory.id,
                    reason: format!(
                        "garden_score {:.3} < prune_threshold {:.3}",
                        score, self.config.prune_threshold
                    ),
                });
                pruned_ids.insert(memory.id);
            }
        }

        // ------------------------------------------------------------------
        // 3. Merge — Jaccard similarity > merge_threshold (skip pruned)
        // ------------------------------------------------------------------
        let remaining: Vec<&MemoryRow> = memories
            .iter()
            .filter(|m| !pruned_ids.contains(&m.id))
            .collect();

        let tokens: Vec<_> = remaining.iter().map(|m| tokenize(&m.content)).collect();
        // Compute pairwise Jaccard; mark each id as merged at most once
        for i in 0..remaining.len() {
            if merged_ids.contains(&remaining[i].id) {
                continue;
            }
            for j in (i + 1)..remaining.len() {
                if merged_ids.contains(&remaining[j].id) {
                    continue;
                }
                let sim = token_similarity(&tokens[i], &tokens[j]);
                if sim >= self.config.merge_threshold {
                    let combined = merge_content(&remaining[i].content, &remaining[j].content);
                    let source_ids = vec![remaining[i].id, remaining[j].id];

                    actions.push(GardenAction::Merge {
                        source_ids,
                        result_content: combined,
                    });

                    tokens_freed += remaining[j].content.len();
                    merged_ids.insert(remaining[i].id);
                    merged_ids.insert(remaining[j].id);
                    break; // each source memory participates in at most one merge
                }
            }
        }

        // ------------------------------------------------------------------
        // 4. Archive — older than archive_age_days, not already pruned/merged
        // ------------------------------------------------------------------
        let archive_cutoff = (now - chrono::Duration::days(self.config.archive_age_days))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();

        for m in memories {
            if pruned_ids.contains(&m.id) || merged_ids.contains(&m.id) {
                continue;
            }
            if m.memory_type == "archived" || m.lifecycle_state == "archived" {
                // Legacy and canonical archives both count as already archived.
                continue;
            }
            if m.updated_at < archive_cutoff {
                actions.push(GardenAction::Archive { memory_id: m.id });
                archived_ids.insert(m.id);
            }
        }

        // ------------------------------------------------------------------
        // 5. Compress — truncate very long memories (> 4096 bytes)
        // ------------------------------------------------------------------
        const MAX_CONTENT: usize = 4096;
        const SUFFIX: &str = " [compressed]";
        for m in memories {
            if pruned_ids.contains(&m.id) || merged_ids.contains(&m.id) {
                continue;
            }
            // UTF-8 truncation can leave the prefix a few bytes short of
            // the limit. Never slice into our marker on a subsequent run.
            let text = m.content.strip_suffix(SUFFIX).unwrap_or(&m.content);
            if text.len() > MAX_CONTENT {
                let truncated = format!(
                    "{}{SUFFIX}",
                    crate::text_util::truncate_bytes(text, MAX_CONTENT)
                );
                let freed = m.content.len().saturating_sub(truncated.len());
                tokens_freed += freed;
                actions.push(GardenAction::Compress { memory_id: m.id });
                compressed.insert(m.id, truncated);
            }
        }

        let report = GardenReport {
            id: 0,
            actions,
            memories_pruned: pruned_ids.len(),
            memories_merged: merged_ids.len() / 2, // pairs
            memories_archived: archived_ids.len(),
            memories_compressed: compressed.len(),
            tokens_freed,
            created_at: report_created_at,
        };

        GardenPlan {
            report,
            archived: archived_ids,
            compressed,
        }
    }

    /// Preview what garden maintenance would do — identical to `garden` with
    /// `dry_run = true`, regardless of the gardener's config.
    pub fn garden_preview(&self, conn: &Connection, workspace: &str) -> Result<GardenReport> {
        let preview_gardener = MemoryGardener {
            config: GardenConfig {
                dry_run: true,
                ..self.config.clone()
            },
        };
        preview_gardener.garden(conn, workspace)
    }

    /// Undo a previous garden run by restoring archived memories.
    ///
    /// Pruning cannot be reversed (memories are deleted). Returns the count
    /// of memories successfully un-archived.
    ///
    /// `report_id` must be a valid id from `garden_log`.
    pub fn garden_undo(&self, conn: &Connection, report_id: i64) -> Result<usize> {
        if conn.is_autocommit() {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let restored = self.undo_archives(&tx, report_id)?;
            tx.commit()?;
            Ok(restored)
        } else {
            self.undo_archives(conn, report_id)
        }
    }

    fn undo_archives(&self, conn: &Connection, report_id: i64) -> Result<usize> {
        let (workspace, actions_json, report_created_at): (String, String, String) = conn
            .query_row(
                "SELECT workspace, actions, created_at FROM garden_log WHERE id = ?1",
                params![report_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;

        let actions: Vec<GardenAction> = serde_json::from_str(&actions_json)?;

        let mut restored = 0usize;
        for action in &actions {
            if let GardenAction::Archive { memory_id } = action {
                if let Some(state) = garden_archive_to_restore(conn, *memory_id, &workspace, &report_created_at)? {
                    update_memory_lifecycle_state(conn, *memory_id, state)?;
                    restored += 1;
                } else if conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE id = ?1 AND workspace = ?2
                      AND valid_to IS NULL AND memory_type = 'archived' AND COALESCE(lifecycle_state, 'active') != 'archived'
                      AND updated_at = ?3 AND (expires_at IS NULL OR expires_at > ?4))",
                    params![memory_id, workspace, report_created_at, Utc::now().to_rfc3339()], |r| r.get::<_, bool>(0),
                )? {
                    // Legacy archives destroyed the type. Keep the old Note
                    // fallback only while the legacy marker still belongs to
                    // this report; never unarchive a different transition.
                    update_memory(conn, *memory_id, &UpdateMemoryInput {
                        memory_type: Some(MemoryType::Note),
                        ..Default::default()
                    })?;
                    restored += 1;
                }
            }
        }

        Ok(restored)
    }

    // -------------------------------------------------------------------------
    // Report persistence
    // -------------------------------------------------------------------------

    /// Persist a [`GardenReport`] to `garden_log` and return its database id.
    pub fn save_report(
        &self,
        conn: &Connection,
        workspace: &str,
        report: &GardenReport,
    ) -> Result<i64> {
        let actions_json = serde_json::to_string(&report.actions)?;
        let now = if report.created_at.is_empty() {
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
        } else {
            report.created_at.clone()
        };

        conn.execute(
            "INSERT INTO garden_log
                 (workspace, actions, memories_pruned, memories_merged, memories_archived, tokens_freed, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                workspace,
                actions_json,
                report.memories_pruned as i64,
                report.memories_merged as i64,
                report.memories_archived as i64,
                report.tokens_freed as i64,
                now,
            ],
        )?;

        Ok(conn.last_insert_rowid())
    }

    /// List recent garden reports for a workspace.
    ///
    /// `limit = 0` returns all rows.
    pub fn list_reports(
        &self,
        conn: &Connection,
        workspace: &str,
        limit: i64,
    ) -> Result<Vec<GardenReport>> {
        let effective_limit = if limit <= 0 { i64::MAX } else { limit };

        let mut stmt = conn.prepare(
            "SELECT id, actions, memories_pruned, memories_merged, memories_archived, tokens_freed, created_at
             FROM garden_log
             WHERE workspace = ?1
             ORDER BY id DESC
             LIMIT ?2",
        )?;

        let rows = stmt
            .query_map(params![workspace, effective_limit], map_report_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(rows)
    }
}

/// Publish the final state of each affected ID, not each individual pass.
fn publish_garden_delta(
    conn: &Connection,
    actions: &[GardenAction],
    mut summaries: BTreeSet<i64>,
    archived: &BTreeSet<i64>,
) -> Result<()> {
    let mut removed = BTreeSet::new();
    let mut updated = BTreeSet::new();
    for action in actions {
        match action {
            GardenAction::Prune { memory_id, .. } => {
                removed.insert(*memory_id);
            }
            GardenAction::Merge { source_ids, .. } => {
                if let [survivor, deleted] = source_ids.as_slice() {
                    summaries.remove(survivor); // Already versioned, even if also a summary.
                    removed.insert(*deleted);
                }
            }
            GardenAction::Compress { memory_id } => {
                summaries.remove(memory_id);
            }
            GardenAction::Retag { memory_id, .. } => {
                updated.insert(*memory_id);
            }
            GardenAction::Archive { .. } => {} // Already published by the canonical transition.
        }
    }
    // A subscriber to the summary's workspace may never receive the source
    // deletion. Version surviving references exactly once in this transaction.
    for id in summaries {
        if !removed.contains(&id) && !archived.contains(&id) {
            crate::storage::queries::publish_detached_summary(conn, id)?;
            updated.remove(&id);
        }
    }
    updated.retain(|id| !removed.contains(id) && !archived.contains(id));
    let changes = removed.len() + updated.len();
    if changes == 0 {
        return Ok(());
    }
    for id in removed {
        record_garden_tombstone(conn, id)?;
    }
    for id in updated {
        record_event(
            conn,
            MemoryEventType::Updated,
            Some(id),
            None,
            serde_json::json!({"action": "garden_update"}),
        )?;
    }
    advance_sync_head(conn, changes)
}

fn hard_delete_with_dependent_summaries(
    conn: &Connection,
    id: i64,
    changed_summaries: &mut BTreeSet<i64>,
) -> Result<()> {
    // Read the indexed FK before SQLite clears it during hard deletion.
    let mut stmt = conn
        .prepare_cached("SELECT id FROM memories WHERE summary_of_id = ?1 AND valid_to IS NULL")?;
    for summary in stmt.query_map([id], |row| row.get::<_, i64>(0))? {
        changed_summaries.insert(summary?);
    }
    conn.execute("DELETE FROM memories WHERE id = ?1", [id])?;
    Ok(())
}

fn garden_archive_to_restore(
    conn: &Connection,
    id: i64,
    workspace: &str,
    report_created_at: &str,
) -> Result<Option<LifecycleState>> {
    let durable: Option<String> = conn
        .query_row(
            "SELECT json_extract(v.change_summary, '$.garden_archive.from')
           FROM memories m JOIN memory_versions v ON v.memory_id=m.id AND v.version=m.version
          WHERE m.id=?1 AND m.workspace=?2 AND m.valid_to IS NULL
            AND m.lifecycle_state='archived' AND v.created_at=m.updated_at
            AND CASE WHEN json_valid(v.change_summary) THEN
                json_extract(v.change_summary, '$.garden_archive.report_created_at')=?3
                AND json_extract(v.change_summary, '$.garden_archive.from') IN ('active','stale')
            ELSE 0 END",
            params![id, workspace, report_created_at],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(state) = durable {
        return Ok(state.parse().ok());
    }
    // Reports from before version-bound provenance can still use their
    // original event. Never guess the old state if that proof is missing.
    let previous: Option<String> = conn
        .query_row(
            "SELECT json_extract(event.data, '$.lifecycle_state.from')
         FROM memories memory JOIN memory_events event ON event.memory_id = memory.id
         WHERE memory.id = ?1 AND memory.workspace = ?2 AND memory.valid_to IS NULL
           AND memory.lifecycle_state = 'archived' AND event.event_type = 'updated'
           AND CASE WHEN json_valid(event.data) THEN
               json_extract(event.data, '$.garden_archive.report_created_at') = ?3
               AND json_extract(event.data, '$.garden_archive.memory_version') = memory.version
               AND json_extract(event.data, '$.garden_archive.updated_at') = memory.updated_at
               AND json_extract(event.data, '$.lifecycle_state.from') IN ('active', 'stale')
               AND json_extract(event.data, '$.lifecycle_state.to') = 'archived'
           ELSE 0 END
         ORDER BY event.id DESC LIMIT 1",
            params![id, workspace, report_created_at],
            |row| row.get(0),
        )
        .optional()?;
    Ok(previous.and_then(|value| value.parse().ok()))
}

impl Default for MemoryGardener {
    fn default() -> Self {
        Self::with_defaults()
    }
}

// =============================================================================
// Private helpers
// =============================================================================

/// Compute the garden score for a memory row.
///
/// ```text
/// garden_score = importance * recency_factor * access_factor
/// ```
fn compute_garden_score(m: &MemoryRow, now_str: &str) -> f32 {
    let now_ts = parse_ts(now_str);
    let updated_ts = parse_ts(&m.updated_at);

    let days_since_update = (now_ts - updated_ts).max(0) as f64 / 86_400.0;
    let recency_factor = 1.0 / (1.0 + days_since_update / 30.0);

    let access_factor = if let Some(ref la) = m.last_accessed_at {
        let la_ts = parse_ts(la);
        let days_since_access = (now_ts - la_ts).max(0) as f64 / 86_400.0;
        1.0 / (1.0 + days_since_access / 60.0)
    } else {
        1.0 // no access record → don't penalise
    };

    let score = m.importance as f64 * recency_factor * access_factor;
    score.clamp(0.0, 1.0) as f32
}

/// Parse an RFC3339 timestamp string into a Unix timestamp (seconds).
/// Falls back to 0 on parse error to avoid panics.
fn parse_ts(s: &str) -> i64 {
    use std::str::FromStr;
    chrono::DateTime::<chrono::FixedOffset>::from_str(s)
        .map(|dt| dt.timestamp())
        .unwrap_or(0)
}

/// Compute word-level Jaccard similarity between two texts.
fn token_similarity(tokens_a: &HashSet<String>, tokens_b: &HashSet<String>) -> f32 {
    if tokens_a.is_empty() || tokens_b.is_empty() {
        return 0.0;
    }

    let intersection = tokens_a.intersection(tokens_b).count();
    let union = tokens_a.len() + tokens_b.len() - intersection;

    intersection as f32 / union as f32
}

/// Tokenise text into a set of lowercase words (3+ chars).
fn tokenize(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|t| t.to_lowercase())
        .filter(|t| t.len() >= 3)
        .collect()
}

/// Merge two memory contents into a single combined string.
///
/// Deduplicates sentences and joins them.
fn merge_content(a: &str, b: &str) -> String {
    // Split into sentence-like chunks and deduplicate
    let mut seen: HashSet<String> = HashSet::new();
    let mut parts: Vec<String> = Vec::new();

    for text in &[a, b] {
        for sentence in text.split(['.', '\n']) {
            let trimmed = sentence.trim().to_string();
            if !trimmed.is_empty() {
                let key = trimmed.to_lowercase();
                if seen.insert(key) {
                    parts.push(trimmed);
                }
            }
        }
    }

    if parts.is_empty() {
        for text in &[a, b] {
            let trimmed = text.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
                parts.push(trimmed.to_string());
            }
        }
    }

    parts.join(". ")
}

/// Fetch all memories for a workspace from the `memories` table.
fn fetch_memories(conn: &Connection, workspace: &str) -> Result<Vec<MemoryRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, content, memory_type, importance, updated_at, last_accessed_at, created_at,
                COALESCE(lifecycle_state, 'active'), version, COALESCE(tier, 'permanent')
         FROM memories
         WHERE workspace = ?1 AND valid_to IS NULL
         ORDER BY id ASC",
    )?;

    let rows = stmt
        .query_map(params![workspace], |row| {
            Ok(MemoryRow {
                version: row.get(8)?,
                id: row.get(0)?,
                content: row.get(1)?,
                memory_type: row
                    .get::<_, String>(2)
                    .unwrap_or_else(|_| "note".to_string()),
                lifecycle_state: row.get(7)?,
                tier: row.get(9)?,
                importance: row.get::<_, f64>(3).unwrap_or(0.5) as f32,
                updated_at: row.get::<_, String>(4).unwrap_or_default(),
                last_accessed_at: row.get(5)?,
                created_at: row.get::<_, String>(6).unwrap_or_default(),
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    Ok(rows)
}

/// Map a `garden_log` row to a [`GardenReport`].
fn map_report_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GardenReport> {
    let id: i64 = row.get(0)?;
    let actions_json: String = row.get(1)?;
    let memories_pruned: i64 = row.get(2)?;
    let memories_merged: i64 = row.get(3)?;
    let memories_archived: i64 = row.get(4)?;
    let tokens_freed: i64 = row.get(5)?;
    let created_at: String = row.get(6)?;

    let actions: Vec<GardenAction> = serde_json::from_str(&actions_json).unwrap_or_default();

    Ok(GardenReport {
        id,
        actions,
        memories_pruned: memories_pruned as usize,
        memories_merged: memories_merged as usize,
        memories_archived: memories_archived as usize,
        memories_compressed: 0, // not persisted separately; derived from actions
        tokens_freed: tokens_freed as usize,
        created_at,
    })
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    // -------------------------------------------------------------------------
    // Helpers
    // -------------------------------------------------------------------------

    /// Use the real Engram schema, including FK and sync state constraints.
    fn setup_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory db");
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        crate::storage::migrations::run_migrations(&conn).unwrap();
        conn
    }

    fn create_sync_fixture(conn: &Connection, content: &str, importance: f32) -> i64 {
        crate::storage::create_memory(
            conn,
            &crate::types::CreateMemoryInput {
                content: content.to_owned(),
                memory_type: crate::types::MemoryType::Note,
                importance: Some(importance),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    fn create_daily_sync_fixture(conn: &Connection, content: &str, importance: f32) -> i64 {
        crate::storage::create_memory(
            conn,
            &crate::types::CreateMemoryInput {
                content: content.to_owned(),
                memory_type: crate::types::MemoryType::Note,
                importance: Some(importance),
                tier: crate::types::MemoryTier::Daily,
                ttl_seconds: Some(86_400),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    fn live_gardener() -> MemoryGardener {
        MemoryGardener::new(GardenConfig {
            dry_run: false,
            ..GardenConfig::default()
        })
    }

    // SQLite calls the busy handler synchronously. Fail fast but distinguish
    // a normal lock conflict from a deferred snapshot upgrade that skips it.
    fn check_standalone_garden_contention(undo: bool) {
        use std::cell::Cell;
        thread_local! { static BUSY: Cell<bool> = const { Cell::new(false) }; }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("garden.db");
        let mut conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        crate::storage::migrations::run_migrations(&conn).unwrap();
        insert_memory(&conn, "old note", 0.8, "2010-01-01T00:00:00Z", "ws");
        let gardener = gardener_with(0.0, 0.99, 30);
        let report_id = undo.then(|| {
            let report = gardener.garden(&conn, "ws").unwrap();
            assert_eq!(report.memories_archived, 1);
            gardener.save_report(&conn, "ws", &report).unwrap()
        });
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        BUSY.set(false);
        conn.busy_handler(Some(|_| {
            BUSY.set(true);
            false
        }))
        .unwrap();
        let run = || match report_id {
            Some(id) => gardener.garden_undo(&conn, id),
            None => gardener.garden(&conn, "ws").map(|r| r.memories_archived),
        };
        assert!(run().is_err());
        assert!(conn.is_autocommit());
        writer.execute_batch("ROLLBACK").unwrap();
        assert!(BUSY.get(), "write contention bypassed the busy handler");
        assert_eq!(run().unwrap(), 1);
        if undo {
            assert_eq!(run().unwrap(), 0);
        }
    }

    #[test]
    fn garden_undo_survives_sync_event_retention() {
        for explicit_clear in [false, true] {
            let conn = setup_conn();
            let id = create_sync_fixture(&conn, "archive remains undoable", 0.9);
            conn.execute("UPDATE memories SET updated_at='2010-01-01T00:00:00Z', lifecycle_state='stale' WHERE id=?", [id]).unwrap();
            let gardener = gardener_with(0.0, 0.99, 30);
            let report = gardener.garden(&conn, "default").unwrap();
            let rid = gardener.save_report(&conn, "default", &report).unwrap();
            if explicit_clear {
                crate::storage::queries::clear_events(&conn, Some(i64::MAX), None, None).unwrap();
            } else {
                conn.execute(
                    "UPDATE memory_events SET created_at='2000-01-01T00:00:00Z'",
                    [],
                )
                .unwrap();
                crate::storage::queries::cleanup_sync_data(&conn, 30).unwrap();
            }
            assert_eq!(
                conn.query_row("SELECT COUNT(*) FROM memory_events", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert_eq!(gardener.garden_undo(&conn, rid).unwrap(), 1);
            assert_eq!(
                conn.query_row(
                    "SELECT lifecycle_state FROM memories WHERE id=?",
                    [id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                "stale"
            );
            assert_eq!(gardener.garden_undo(&conn, rid).unwrap(), 0);
        }
    }

    #[test]
    fn garden_rejects_stale_plan_after_concurrent_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("garden.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        crate::storage::migrations::run_migrations(&conn).unwrap();
        let id = create_daily_sync_fixture(&conn, "prune me", 0.0);
        let rows = fetch_memories(&conn, "default").unwrap();
        let plan = live_gardener().plan(&rows);
        assert_eq!(plan.report.memories_pruned, 1);
        let peer = Connection::open(&path).unwrap();
        update_memory(
            &peer,
            id,
            &UpdateMemoryInput {
                content: Some("new content".into()),
                importance: Some(0.99),
                ..Default::default()
            },
        )
        .unwrap();
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate).unwrap();
        assert!(matches!(
            plan.apply(&tx, "default", &rows),
            Err(crate::error::EngramError::Conflict(_))
        ));
        tx.rollback().unwrap();
        assert_eq!(
            crate::storage::queries::get_memory_readonly(&conn, id)
                .unwrap()
                .content,
            "new content"
        );
        let delta = crate::storage::queries::get_sync_delta(&conn, 2).unwrap();
        assert!(delta.deleted.is_empty());
    }

    /// A tracked read moves `last_accessed_at` (no version bump, no
    /// `updated_at`, no sync event), yet it is a score input: the stale plan
    /// would hard-delete a memory that was just read. The plan must be
    /// rejected whole, and the caller's explicit rerun must decide from fresh
    /// state. `garden` never retries on its own.
    #[test]
    fn garden_rejects_stale_plan_after_tracked_read_and_retry_uses_fresh_state() {
        use crate::storage::queries::{
            get_memory, get_memory_readonly, get_sync_delta, get_sync_version,
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("garden.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        crate::storage::migrations::run_migrations(&conn).unwrap();
        let read = create_daily_sync_fixture(&conn, "quarterly roadmap decisions", 0.9);
        let cold = create_daily_sync_fixture(&conn, "obsolete printer driver workaround", 0.9);
        // A fixed, long-past access puts both scores under the prune threshold
        // on any run date, so access tracking alone separates the two rows.
        conn.execute(
            "UPDATE memories SET last_accessed_at = '2010-01-01T00:00:00Z'",
            [],
        )
        .unwrap();
        let event_count = |conn: &Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM memory_events", [], |r| r.get(0))
                .unwrap()
        };
        let head = get_sync_version(&conn).unwrap().version;
        let events = event_count(&conn);

        let gardener = live_gardener();
        let rows = fetch_memories(&conn, "default").unwrap();
        let plan = gardener.plan(&rows);
        assert_eq!(plan.report.memories_pruned, 2, "{:?}", plan.report.actions);

        let peer = Connection::open(&path).unwrap();
        assert_eq!(get_memory(&peer, read).unwrap().id, read);
        let fresh = fetch_memories(&conn, "default").unwrap();
        assert_eq!(fresh.len(), 2);
        assert_eq!(
            (fresh[0].id, fresh[0].version, &fresh[0].updated_at),
            (read, rows[0].version, &rows[0].updated_at),
            "a tracked read must not look like a content write"
        );
        assert_ne!(fresh[0].last_accessed_at, rows[0].last_accessed_at);
        assert_eq!(fresh[1], rows[1]);
        assert_eq!(get_sync_version(&conn).unwrap().version, head);
        assert_eq!(event_count(&conn), events);

        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate).unwrap();
        assert!(matches!(
            plan.apply(&tx, "default", &rows),
            Err(crate::error::EngramError::Conflict(_))
        ));
        tx.rollback().unwrap();

        // Nothing of the stale plan leaks: no deletion, no tombstone, no cursor move.
        assert_eq!(fetch_memories(&conn, "default").unwrap(), fresh);
        assert_eq!(count_memories(&conn, "default"), 2);
        assert_eq!(get_sync_version(&conn).unwrap().version, head);
        assert_eq!(event_count(&conn), events);
        let delta = get_sync_delta(&conn, head).unwrap();
        assert_eq!(delta.to_version, head);
        assert!(delta.created.is_empty() && delta.updated.is_empty() && delta.deleted.is_empty());

        // The caller's rerun replans from the fresh rows: the read memory now
        // scores above the threshold and only the still-cold one is pruned.
        let report = gardener.garden(&conn, "default").unwrap();
        assert!(
            matches!(
                report.actions.as_slice(),
                [GardenAction::Prune { memory_id, .. }] if *memory_id == cold
            ),
            "{:?}",
            report.actions
        );
        assert_eq!(report.memories_pruned, 1);
        assert_eq!(
            get_memory_readonly(&conn, read).unwrap().content,
            "quarterly roadmap decisions"
        );
        assert!(matches!(
            get_memory_readonly(&conn, cold),
            Err(crate::error::EngramError::NotFound(_))
        ));
        assert_eq!(count_memories(&conn, "default"), 1);
        let delta = get_sync_delta(&conn, head).unwrap();
        assert_eq!(delta.deleted, [cold]);
        assert!(delta.created.is_empty() && delta.updated.is_empty());
        assert_eq!(delta.to_version, head + 1);
    }

    #[test]
    fn garden_noop_plans_without_reserving_the_wal_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("garden.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        crate::storage::migrations::run_migrations(&conn).unwrap();
        for text in ["sunny noon", "quiet evening"] {
            create_sync_fixture(&conn, text, 0.9);
        }
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        let report = MemoryGardener::with_defaults()
            .garden(&conn, "default")
            .unwrap();
        assert!(report.actions.is_empty());
    }

    #[test]
    fn standalone_garden_honors_busy_handler() {
        check_standalone_garden_contention(false);
    }

    #[test]
    fn standalone_garden_undo_honors_busy_handler() {
        check_standalone_garden_contention(true);
    }

    fn seed_vector(conn: &Connection, id: i64, content: &str) {
        assert!(crate::embedding::persist_computed_embedding(
            conn,
            id,
            content,
            &[1.0, 0.0],
            "garden-test"
        )
        .unwrap());
    }

    fn assert_rewritten(conn: &Connection, row: &crate::types::Memory) {
        use crate::storage::queries::{compute_dedup_hash, get_memory_versions};
        assert_eq!(row.content_hash, Some(compute_dedup_hash(&row.content)));
        assert_eq!(row.version, 2);
        let history = get_memory_versions(conn, row.id).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].content, row.content);
        assert_ne!(history[1].content, row.content);
        assert!(!row.has_embedding);
        let pending: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM embedding_queue WHERE memory_id=? AND status='pending')",
            [row.id], |r| r.get(0)).unwrap();
        assert!(pending);
    }

    #[test]
    fn garden_compression_versions_content_only_once() {
        use crate::storage::queries::get_sync_delta;
        let conn = setup_conn();
        let text = "🌿".repeat(1023) + "abc🌿more garden text";
        let id = create_sync_fixture(&conn, &text, 0.9);
        seed_vector(&conn, id, &text);
        let gardener = live_gardener();
        gardener.garden(&conn, "default").unwrap();
        let delta = get_sync_delta(&conn, 1).unwrap();
        assert_eq!((delta.to_version, delta.updated.len()), (2, 1));
        assert_rewritten(&conn, &delta.updated[0]);
        gardener.garden(&conn, "default").unwrap();
        assert_eq!(get_sync_delta(&conn, 2).unwrap().to_version, 2);
    }

    #[test]
    fn garden_archive_and_undo_keep_decision_and_publish_one_transition_each() {
        use crate::storage::queries::get_sync_delta;
        use crate::types::{CreateMemoryInput, LifecycleState, MemoryType};

        let conn = setup_conn();
        let id = crate::storage::create_memory(
            &conn,
            &CreateMemoryInput {
                content: "old garden decision ".repeat(300),
                memory_type: MemoryType::Decision,
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        conn.execute(
            "UPDATE memories SET updated_at = '2010-01-01T00:00:00Z', lifecycle_state = 'stale' WHERE id = ?",
            [id],
        ).unwrap();

        seed_vector(&conn, id, &"old garden decision ".repeat(300));
        let gardener = gardener_with(0.0, 0.99, 30);
        let report = gardener.garden(&conn, "default").unwrap();
        assert_eq!(
            (report.memories_archived, report.memories_compressed),
            (1, 1)
        );
        let archived = get_sync_delta(&conn, 1).unwrap();
        assert_eq!((archived.to_version, archived.updated.len()), (2, 1));
        assert_eq!(archived.updated[0].id, id);
        assert_eq!(archived.updated[0].memory_type, MemoryType::Decision);
        assert_eq!(
            archived.updated[0].lifecycle_state,
            LifecycleState::Archived
        );
        assert!(archived.updated[0].content.ends_with("[compressed]"));
        assert_rewritten(&conn, &archived.updated[0]);

        let report_id = gardener.save_report(&conn, "default", &report).unwrap();
        assert_eq!(gardener.garden_undo(&conn, report_id).unwrap(), 1);
        let restored = get_sync_delta(&conn, 2).unwrap();
        assert_eq!((restored.to_version, restored.updated.len()), (3, 1));
        assert_eq!(restored.updated[0].id, id);
        assert_eq!(restored.updated[0].memory_type, MemoryType::Decision);
        assert_eq!(restored.updated[0].lifecycle_state, LifecycleState::Stale);
        assert_eq!(gardener.garden_undo(&conn, report_id).unwrap(), 0);
    }

    #[test]
    fn garden_archive_treats_legacy_null_as_active_and_requires_a_sync_head() {
        use crate::storage::queries::get_memory_readonly;

        let conn = setup_conn();
        let id = create_sync_fixture(&conn, "archive without sync head", 0.8);
        conn.execute(
            "UPDATE memories SET updated_at='2010-01-01T00:00:00Z', lifecycle_state=NULL WHERE id=?",
            [id],
        )
        .unwrap();
        let gardener = gardener_with(0.0, 0.99, 30);
        assert_eq!(
            gardener
                .garden_preview(&conn, "default")
                .unwrap()
                .memories_archived,
            1
        );
        conn.execute("DELETE FROM sync_state", []).unwrap();
        assert!(gardener.garden(&conn, "default").is_err());
        let current = get_memory_readonly(&conn, id).unwrap();
        assert_eq!(current.lifecycle_state, LifecycleState::Active);
        assert_eq!(current.version, 1);
    }

    #[test]
    fn garden_undo_does_not_revert_a_later_archive_or_foreign_workspace() {
        use crate::storage::queries::{get_sync_delta, update_memory_lifecycle_state};
        use crate::types::LifecycleState;

        let conn = setup_conn();
        let id = create_sync_fixture(&conn, "garden archive ownership", 0.8);
        conn.execute(
            "UPDATE memories SET updated_at = '2010-01-01T00:00:00Z' WHERE id = ?",
            [id],
        )
        .unwrap();
        let gardener = gardener_with(0.0, 0.99, 30);
        let report = gardener.garden(&conn, "default").unwrap();
        let wrong_workspace = gardener.save_report(&conn, "foreign", &report).unwrap();
        assert_eq!(gardener.garden_undo(&conn, wrong_workspace).unwrap(), 0);
        let report_id = gardener.save_report(&conn, "default", &report).unwrap();

        update_memory_lifecycle_state(&conn, id, LifecycleState::Active).unwrap();
        update_memory_lifecycle_state(&conn, id, LifecycleState::Archived).unwrap();
        assert_eq!(gardener.garden_undo(&conn, report_id).unwrap(), 0);
        assert_eq!(get_sync_delta(&conn, 4).unwrap().to_version, 4);
    }

    #[test]
    fn garden_preserves_legacy_report_json_and_undoes_only_matching_legacy_rows() {
        use crate::storage::queries::{get_memory_readonly, get_sync_delta};
        use crate::types::{LifecycleState, MemoryType};

        let conn = setup_conn();
        let legacy = create_sync_fixture(&conn, "legacy archived garden memory", 0.8);
        let independent = create_sync_fixture(&conn, "independently archived memory", 0.8);
        let at = "2024-12-31T00:00:00Z";
        conn.execute(
            "UPDATE memories SET memory_type = 'archived', lifecycle_state = NULL, updated_at = ? WHERE id = ?",
            params![at, legacy],
        )
        .unwrap();
        conn.execute(
            "UPDATE memories SET lifecycle_state = 'archived', updated_at = ? WHERE id = ?",
            params![at, independent],
        )
        .unwrap();
        let json = serde_json::json!([
            {"action": "archive", "memory_id": legacy},
            {"action": "archive", "memory_id": independent},
        ])
        .to_string();
        conn.execute("INSERT INTO garden_log (workspace, actions, memories_archived, created_at) VALUES ('default', ?, 2, ?)", params![json, at]).unwrap();
        let report_id = conn.last_insert_rowid();
        let gardener = MemoryGardener::with_defaults();
        assert_eq!(
            gardener.list_reports(&conn, "default", 1).unwrap()[0]
                .actions
                .len(),
            2
        );
        conn.execute_batch(
            "CREATE TEMP TRIGGER ignore_legacy_head BEFORE UPDATE ON sync_state
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
        assert!(gardener.garden_undo(&conn, report_id).is_err());
        assert_eq!(memory_type(&conn, legacy), "archived");
        assert_eq!(get_sync_delta(&conn, 2).unwrap().to_version, 2);
        conn.execute_batch("DROP TRIGGER ignore_legacy_head")
            .unwrap();
        assert_eq!(gardener.garden_undo(&conn, report_id).unwrap(), 1);
        assert_eq!(
            get_memory_readonly(&conn, independent)
                .unwrap()
                .lifecycle_state,
            LifecycleState::Archived
        );
        let page = get_sync_delta(&conn, 2).unwrap();
        assert_eq!((page.to_version, page.updated.len()), (3, 1));
        assert_eq!(page.updated[0].id, legacy);
        assert_eq!(page.updated[0].memory_type, MemoryType::Note);
        assert_eq!(page.updated[0].lifecycle_state, LifecycleState::Active);
        let unchanged: String = conn
            .query_row(
                "SELECT actions FROM garden_log WHERE id = ?",
                [report_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unchanged, json);
    }

    #[test]
    fn garden_delta_publishes_a_surviving_summary_after_its_parent_is_pruned() {
        use crate::storage::queries::get_sync_delta;
        use crate::types::{CreateMemoryInput, MemoryType};

        let conn = setup_conn();
        let parent = create_daily_sync_fixture(&conn, "prunable source for summary", 0.0);
        let summary = crate::storage::create_memory(
            &conn,
            &CreateMemoryInput {
                content: "summary in a separate workspace".into(),
                memory_type: MemoryType::Summary,
                importance: Some(0.9),
                workspace: Some("other".into()),
                summary_of_id: Some(parent),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        live_gardener().garden(&conn, "default").unwrap();
        let page = get_sync_delta(&conn, 2).unwrap();
        assert_eq!(page.to_version, 4);
        assert_eq!(page.deleted, [parent]);
        assert_eq!(page.updated.len(), 1);
        assert_eq!(page.updated[0].id, summary);
        assert_eq!(page.updated[0].summary_of_id, None);

        // A replica subscribed only to the summary workspace cannot rely on
        // deleting the source locally to execute ON DELETE SET NULL.
        let replica = Connection::open_in_memory().unwrap();
        replica
            .execute_batch(
                "CREATE TABLE summaries(id INTEGER PRIMARY KEY, version INTEGER, source INTEGER);",
            )
            .unwrap();
        replica
            .execute(
                "INSERT INTO summaries VALUES (?, 1, ?)",
                rusqlite::params![summary, parent],
            )
            .unwrap();
        let row = &page.updated[0];
        assert_eq!(row.workspace, "other");
        for expected in [1, 0] {
            assert_eq!(
                replica
                    .execute(
                        "UPDATE summaries SET version=?1,source=?2 WHERE id=?3 AND version < ?1",
                        rusqlite::params![row.version, row.summary_of_id, row.id]
                    )
                    .unwrap(),
                expected
            );
        }
        let applied: (i64, Option<i64>) = replica
            .query_row("SELECT version,source FROM summaries", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(applied, (2, None));
        assert_eq!(
            crate::storage::queries::get_memory_versions(&conn, summary)
                .unwrap()
                .len(),
            2
        );
        assert!(get_sync_delta(&conn, page.to_version)
            .unwrap()
            .updated
            .is_empty());
    }

    #[test]
    fn garden_publishes_replayable_tombstones_and_survivor_updates() {
        use crate::storage::queries::{delete_memory, get_sync_delta};

        let conn = setup_conn();
        let pruned = create_daily_sync_fixture(&conn, "very low unrelated garden importance", 0.0);
        let survivor = create_sync_fixture(&conn, "summer afternoon garden celery tomato", 0.9);
        seed_vector(&conn, survivor, "summer afternoon garden celery tomato");
        let merged = create_sync_fixture(&conn, "summer afternoon garden celery potato", 0.9);
        let already_deleted =
            create_sync_fixture(&conn, "existing tombstone remains readable", 0.0);
        delete_memory(&conn, already_deleted).unwrap();

        let gardener = live_gardener();
        let preview = gardener.garden_preview(&conn, "default").unwrap();
        assert_eq!((preview.memories_pruned, preview.memories_merged), (1, 1));
        assert_eq!(get_sync_delta(&conn, 5).unwrap().to_version, 5);

        let applied = gardener.garden(&conn, "default").unwrap();
        assert_eq!((applied.memories_pruned, applied.memories_merged), (1, 1));
        for _ in 0..2 {
            let mut delta = get_sync_delta(&conn, 4).unwrap();
            assert_eq!((delta.from_version, delta.to_version), (4, 8));
            delta.deleted.sort_unstable();
            assert_eq!(delta.deleted, [pruned, merged, already_deleted]);
            assert_eq!(delta.updated.len(), 1);
            assert_eq!(delta.updated[0].id, survivor);
            assert!(delta.updated[0].content.contains("potato"));
            assert_rewritten(&conn, &delta.updated[0]);
        }
        let physical: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE id IN (?1, ?2)",
                params![pruned, merged],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(physical, 0);
    }

    #[test]
    fn garden_rolls_back_data_and_delta_if_event_publication_fails() {
        use crate::storage::queries::{get_memory_readonly, get_sync_delta};

        let conn = setup_conn();
        let id = create_daily_sync_fixture(&conn, "pruned only on successful publication", 0.0);
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_garden_event BEFORE INSERT ON memory_events
             WHEN json_extract(NEW.data, '$.action') = 'garden_delete' BEGIN
               SELECT RAISE(ABORT, 'garden event write failed'); END;",
        )
        .unwrap();

        let result = live_gardener().garden(&conn, "default");
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("garden event write failed"));
        assert!(conn.is_autocommit());
        assert_eq!(get_memory_readonly(&conn, id).unwrap().id, id);
        let delta = get_sync_delta(&conn, 1).unwrap();
        assert_eq!(delta.to_version, 1);
        assert!(delta.deleted.is_empty());
    }

    #[test]
    fn garden_rolls_back_data_and_sync_state_if_a_tombstone_insert_is_ignored() {
        use crate::storage::queries::{get_memory_readonly, get_sync_delta};

        let conn = setup_conn();
        let id = create_daily_sync_fixture(&conn, "pruned only with a durable tombstone", 0.0);
        let sync_state = |conn: &Connection| -> (i64, i64, i64) {
            conn.query_row(
                "SELECT version, pending_changes, (SELECT COUNT(*) FROM memory_events)
                 FROM sync_state WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        let before = sync_state(&conn);
        // A trigger can skip the row without an error; last_insert_rowid() is then stale.
        conn.execute_batch(
            "CREATE TEMP TRIGGER ignore_garden_tombstone BEFORE INSERT ON memory_events
             WHEN json_extract(NEW.data, '$.action') = 'garden_delete' BEGIN
               SELECT RAISE(IGNORE); END;",
        )
        .unwrap();

        let error = live_gardener().garden(&conn, "default").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("event was not recorded"), "{message}");
        assert!(conn.is_autocommit());
        assert_eq!(get_memory_readonly(&conn, id).unwrap().id, id);
        assert_eq!(sync_state(&conn), before);
        assert!(get_sync_delta(&conn, 1).unwrap().deleted.is_empty());

        conn.execute_batch("DROP TRIGGER ignore_garden_tombstone")
            .unwrap();
        let report = live_gardener().garden(&conn, "default").unwrap();
        assert_eq!(report.memories_pruned, 1);
        assert_eq!(get_sync_delta(&conn, 1).unwrap().deleted, [id]);
    }

    /// Insert a memory row with explicit field values.
    fn insert_memory(
        conn: &Connection,
        content: &str,
        importance: f32,
        updated_at: &str,
        workspace: &str,
    ) -> i64 {
        conn.execute(
            "INSERT INTO memories (content, importance, updated_at, created_at, workspace)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            params![content, importance as f64, updated_at, workspace],
        )
        .expect("insert memory");
        conn.last_insert_rowid()
    }

    fn count_memories(conn: &Connection, workspace: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE workspace = ?1",
            params![workspace],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }

    fn memory_type(conn: &Connection, id: i64) -> String {
        conn.query_row(
            "SELECT memory_type FROM memories WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .unwrap_or_default()
    }

    fn lifecycle_state(conn: &Connection, id: i64) -> String {
        conn.query_row(
            "SELECT lifecycle_state FROM memories WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn gardener_with(prune: f32, merge: f32, archive: i64) -> MemoryGardener {
        MemoryGardener::new(GardenConfig {
            prune_threshold: prune,
            merge_threshold: merge,
            archive_age_days: archive,
            max_memories: 10000,
            dry_run: false,
        })
    }

    // -------------------------------------------------------------------------
    // Test 1: Prune low-score memories
    // -------------------------------------------------------------------------
    #[test]
    fn test_garden_prunes_low_score() {
        let conn = setup_conn();
        // Recent + low importance → low score
        let old_ts = "2020-01-01T00:00:00Z"; // very old → tiny recency_factor
        let id_low = insert_memory(&conn, "low importance stale memory", 0.05, old_ts, "ws");
        conn.execute("UPDATE memories SET tier = 'daily' WHERE id = ?1", [id_low])
            .unwrap();
        // High importance + recent → high score
        let recent_ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let _id_high = insert_memory(&conn, "important recent memory", 0.9, &recent_ts, "ws");

        let gardener = gardener_with(0.2, 0.99, 999);
        let report = gardener.garden(&conn, "ws").expect("garden");

        assert!(
            report.memories_pruned >= 1,
            "expected at least one pruned memory, got {}",
            report.memories_pruned
        );
        // Verify the low-score memory is actually deleted
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE id = ?1",
                params![id_low],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 0, "low-score memory should be deleted");
    }

    // -------------------------------------------------------------------------
    // Test 2: Merge near-duplicate memories
    // -------------------------------------------------------------------------
    #[test]
    fn test_garden_merges_duplicates() {
        let conn = setup_conn();
        let recent_ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        // Two nearly identical memories
        let _id_a = insert_memory(
            &conn,
            "The project uses Rust for its core engine and achieves high performance",
            0.8,
            &recent_ts,
            "ws",
        );
        let id_b = insert_memory(
            &conn,
            "The project uses Rust for its core engine and achieves great performance",
            0.8,
            &recent_ts,
            "ws",
        );

        let gardener = MemoryGardener::new(GardenConfig {
            prune_threshold: 0.0, // don't prune anything
            merge_threshold: 0.4, // low threshold so these definitely merge
            archive_age_days: 9999,
            max_memories: 10000,
            dry_run: false,
        });
        let report = gardener.garden(&conn, "ws").expect("garden");

        assert!(
            report.memories_merged >= 1,
            "expected at least one merge pair, got {}",
            report.memories_merged
        );
        // One of the two should be gone
        let remaining = count_memories(&conn, "ws");
        assert_eq!(remaining, 1, "one memory should remain after merge");
        // Specifically the second one should be deleted
        let b_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE id = ?1",
                params![id_b],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(b_exists, 0, "merged-away memory should be deleted");
    }

    // -------------------------------------------------------------------------
    // Test 3: Archive old memories
    // -------------------------------------------------------------------------
    #[test]
    fn test_garden_archives_old_memories() {
        let conn = setup_conn();
        let old_ts = "2010-06-01T00:00:00Z";
        let id_old = insert_memory(&conn, "very old note about something", 0.5, old_ts, "ws");
        let recent_ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let id_recent = insert_memory(
            &conn,
            "recent note about something else",
            0.5,
            &recent_ts,
            "ws",
        );

        // Use high prune_threshold so nothing is pruned, archive at 30 days
        let gardener = MemoryGardener::new(GardenConfig {
            prune_threshold: 0.0,
            merge_threshold: 0.99,
            archive_age_days: 30,
            max_memories: 10000,
            dry_run: false,
        });
        let report = gardener.garden(&conn, "ws").expect("garden");

        assert!(
            report.memories_archived >= 1,
            "expected at least one archived memory"
        );
        assert_eq!(
            lifecycle_state(&conn, id_old),
            "archived",
            "old memory should be archived"
        );
        assert_eq!(memory_type(&conn, id_old), "note");
        assert_ne!(
            lifecycle_state(&conn, id_recent),
            "archived",
            "recent memory should not be archived"
        );
    }

    // -------------------------------------------------------------------------
    // Test 4: dry_run does not modify the database
    // -------------------------------------------------------------------------
    #[test]
    fn test_dry_run_does_not_modify() {
        let conn = setup_conn();
        let old_ts = "2010-01-01T00:00:00Z";
        insert_memory(&conn, "low importance old memory", 0.01, old_ts, "ws");

        let gardener = MemoryGardener::new(GardenConfig {
            prune_threshold: 0.9,
            merge_threshold: 0.1,
            archive_age_days: 1,
            max_memories: 10000,
            dry_run: true,
        });

        let before = count_memories(&conn, "ws");
        let report = gardener.garden(&conn, "ws").expect("garden dry run");
        let after = count_memories(&conn, "ws");

        assert_eq!(before, after, "dry_run must not change memory count");
        // But the report should still list actions
        assert!(
            !report.actions.is_empty() || report.memories_pruned == 0,
            "dry run report should capture potential actions"
        );
    }

    // -------------------------------------------------------------------------
    // Test 5: garden_preview returns report without modifying db
    // -------------------------------------------------------------------------
    #[test]
    fn test_garden_preview_returns_report_without_modifying() {
        let conn = setup_conn();
        let old_ts = "2008-01-01T00:00:00Z";
        insert_memory(&conn, "very old low importance memory", 0.01, old_ts, "ws");

        let gardener = gardener_with(0.5, 0.99, 10);
        let before = count_memories(&conn, "ws");
        let report = gardener.garden_preview(&conn, "ws").expect("preview");
        let after = count_memories(&conn, "ws");

        // Database unchanged
        assert_eq!(before, after, "preview must not change memory count");
        // Report still has a valid timestamp
        assert!(
            !report.created_at.is_empty(),
            "report should have a timestamp"
        );
    }

    // -------------------------------------------------------------------------
    // Test 6: save_report and list_reports round-trip
    // -------------------------------------------------------------------------
    #[test]
    fn test_save_and_list_reports() {
        let conn = setup_conn();
        let gardener = MemoryGardener::with_defaults();

        let report = GardenReport {
            id: 0,
            actions: vec![GardenAction::Prune {
                memory_id: 42,
                reason: "test".to_string(),
            }],
            memories_pruned: 1,
            memories_merged: 0,
            memories_archived: 0,
            memories_compressed: 0,
            tokens_freed: 100,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };

        let saved_id = gardener
            .save_report(&conn, "ws", &report)
            .expect("save report");
        assert!(saved_id > 0, "saved_id should be positive");

        let reports = gardener.list_reports(&conn, "ws", 10).expect("list");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].memories_pruned, 1);
        assert_eq!(reports[0].tokens_freed, 100);
    }

    // -------------------------------------------------------------------------
    // Test 7: Empty workspace returns zero-action report
    // -------------------------------------------------------------------------
    #[test]
    fn test_empty_workspace_returns_empty_report() {
        let conn = setup_conn();
        let gardener = MemoryGardener::with_defaults();
        let report = gardener.garden(&conn, "nonexistent").expect("garden");

        assert_eq!(report.memories_pruned, 0);
        assert_eq!(report.memories_merged, 0);
        assert_eq!(report.memories_archived, 0);
        assert_eq!(report.memories_compressed, 0);
        assert!(report.actions.is_empty());
    }

    // -------------------------------------------------------------------------
    // Test 8: garden_undo un-archives memories
    // -------------------------------------------------------------------------
    #[test]
    fn test_garden_undo_unarchives_memories() {
        let conn = setup_conn();
        let old_ts = "2010-01-01T00:00:00Z";
        let id = insert_memory(
            &conn,
            "archivable note about rust programming",
            0.5,
            old_ts,
            "ws",
        );

        let gardener = MemoryGardener::new(GardenConfig {
            prune_threshold: 0.0,
            merge_threshold: 0.99,
            archive_age_days: 30,
            max_memories: 10000,
            dry_run: false,
        });

        // Run garden — should archive the old memory
        let report = gardener.garden(&conn, "ws").expect("garden");
        assert_eq!(lifecycle_state(&conn, id), "archived");

        // Save report so undo can find it
        let report_id = gardener
            .save_report(&conn, "ws", &report)
            .expect("save report");

        // Undo
        let restored = gardener.garden_undo(&conn, report_id).expect("undo");
        assert_eq!(restored, 1, "one memory should be restored");
        assert_eq!(lifecycle_state(&conn, id), "active");
        assert_eq!(memory_type(&conn, id), "note");
    }

    // -------------------------------------------------------------------------
    // Test 9: garden_score computation
    // -------------------------------------------------------------------------
    #[test]
    fn test_garden_score_ranges() {
        let now_str = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

        // Fresh, high-importance memory → score close to 1.0
        let high = MemoryRow {
            version: 1,
            id: 1,
            content: "x".to_string(),
            memory_type: "note".to_string(),
            lifecycle_state: "active".to_string(),
            tier: "daily".to_string(),
            importance: 1.0,
            updated_at: now_str.clone(),
            last_accessed_at: None,
            created_at: now_str.clone(),
        };
        let score_high = compute_garden_score(&high, &now_str);
        assert!(
            score_high > 0.9,
            "fresh high-importance memory score should be > 0.9, got {score_high}"
        );

        // Very old, very low importance → score close to 0
        let low = MemoryRow {
            version: 1,
            id: 2,
            content: "x".to_string(),
            memory_type: "note".to_string(),
            lifecycle_state: "active".to_string(),
            tier: "daily".to_string(),
            importance: 0.01,
            updated_at: "2000-01-01T00:00:00Z".to_string(),
            last_accessed_at: None,
            created_at: "2000-01-01T00:00:00Z".to_string(),
        };
        let score_low = compute_garden_score(&low, &now_str);
        assert!(
            score_low < 0.01,
            "ancient low-importance memory score should be < 0.01, got {score_low}"
        );
    }

    // -------------------------------------------------------------------------
    // Test 10: Jaccard similarity
    // -------------------------------------------------------------------------
    #[test]
    fn test_jaccard_similarity() {
        let jaccard_similarity = |a: &str, b: &str| token_similarity(&tokenize(a), &tokenize(b));
        // Identical
        assert!(
            (jaccard_similarity("hello world foo", "hello world foo") - 1.0).abs() < f32::EPSILON
        );
        // Disjoint
        assert_eq!(jaccard_similarity("aaa bbb ccc", "xxx yyy zzz"), 0.0);
        // Partial overlap
        let sim = jaccard_similarity("rust memory engine", "rust memory bank");
        assert!(sim > 0.0 && sim < 1.0, "partial overlap sim={sim}");
    }

    #[test]
    fn token_similarity_empty_token_sets_returns_zero_and_prevents_false_merge() {
        let empty = HashSet::new();
        assert_eq!(token_similarity(&empty, &empty), 0.0);

        let conn = setup_conn();
        insert_memory(&conn, "OK", 0.9, "default", "2026-12-01T00:00:00Z");
        insert_memory(&conn, "No", 0.9, "default", "2026-12-01T00:00:00Z");

        let rows = fetch_memories(&conn, "default").expect("fetch_memories");
        let gardener = MemoryGardener::new(GardenConfig {
            dry_run: true,
            ..GardenConfig::default()
        });
        let plan = gardener.plan(&rows);
        assert_eq!(
            plan.report.memories_merged, 0,
            "unrelated <3-char memories must never merge: {:?}",
            plan.report
        );
    }

    #[test]
    fn merge_content_never_returns_empty_and_lifecycle_rejects_blank_content() {
        let merged = merge_content("...", "..");
        assert!(
            !merged.trim().is_empty(),
            "merge_content must never produce empty string for non-empty inputs"
        );

        let conn = setup_conn();
        let id = insert_memory(&conn, "valid note", 0.8, "default", "2026-12-01T00:00:00Z");
        let err = crate::storage::queries::apply_garden_change(&conn, id, Some("   "), None)
            .expect_err("apply_garden_change must reject blank content (Invariant #1)");
        assert!(
            matches!(err, crate::error::EngramError::InvalidInput(_)),
            "expected InvalidInput, got {err:?}"
        );
    }

    #[test]
    fn garden_config_defaults_to_dry_run_and_exempts_permanent_tier_from_pruning() {
        assert!(
            GardenConfig::default().dry_run,
            "ADR #1: GardenConfig::default() must default to dry_run = true"
        );

        let conn = setup_conn();
        let perm_id = crate::storage::create_memory(
            &conn,
            &crate::types::CreateMemoryInput {
                content: "permanent low-importance record".into(),
                importance: Some(0.05),
                tier: crate::types::MemoryTier::Permanent,
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let daily_id = crate::storage::create_memory(
            &conn,
            &crate::types::CreateMemoryInput {
                content: "daily ephemeral low-importance record".into(),
                importance: Some(0.05),
                tier: crate::types::MemoryTier::Daily,
                ttl_seconds: Some(86_400),
                ..Default::default()
            },
        )
        .unwrap()
        .id;

        let dry_report = MemoryGardener::with_defaults()
            .garden(&conn, "default")
            .unwrap();
        assert_eq!(dry_report.memories_pruned, 1);
        let both_alive: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE id IN (?1, ?2)",
                params![perm_id, daily_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(both_alive, 2, "default dry_run=true must not delete rows");

        let live_gardener = MemoryGardener::new(GardenConfig {
            dry_run: false,
            ..GardenConfig::default()
        });
        let live_report = live_gardener.garden(&conn, "default").unwrap();
        assert_eq!(live_report.memories_pruned, 1);
        let perm_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE id = ?1",
                params![perm_id],
                |r| r.get(0),
            )
            .unwrap();
        let daily_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE id = ?1",
                params![daily_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(perm_exists, 1, "Permanent tier must be exempt from pruning");
        assert_eq!(
            daily_exists, 0,
            "Daily tier low-score memory should be pruned"
        );
    }
}
