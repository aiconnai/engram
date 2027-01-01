use super::{MeilisearchBackend, SqliteBackend, StorageBackend};
use crate::error::EngramError;
use crate::storage::backend::HealthStatus;
use crate::types::{ListOptions, MemoryId, SortField, SortOrder};
use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tokio::time::{sleep, Duration};
use tracing::{error, info};

pub struct MeilisearchIndexer {
    sqlite: Arc<SqliteBackend>,
    meilisearch: Arc<MeilisearchBackend>,
    sync_interval: Duration,
    last_sync_timestamp: AtomicI64,
}

impl MeilisearchIndexer {
    pub fn new(
        sqlite: Arc<SqliteBackend>,
        meilisearch: Arc<MeilisearchBackend>,
        sync_interval_secs: u64,
    ) -> Self {
        Self {
            sqlite,
            meilisearch,
            sync_interval: Duration::from_secs(sync_interval_secs),
            last_sync_timestamp: AtomicI64::new(0),
        }
    }

    pub async fn start(self: Arc<Self>) {
        info!("Starting Meilisearch indexer Service");

        // Initial sync on startup (could be optimized to check state)
        if let Err(e) = self.run_full_sync().await {
            error!(error = %crate::observability::redact::redacted(&e), "Initial full sync failed");
        }

        loop {
            sleep(self.sync_interval).await;
            if let Err(e) = self.run_incremental_sync().await {
                error!(error = %crate::observability::redact::redacted(&e), "Incremental sync failed");
            }
        }
    }

    /// Check Meilisearch health against the real live memory count in SQLite.
    pub fn health_check(&self) -> Result<HealthStatus, EngramError> {
        let now = chrono::Utc::now().to_rfc3339();
        let live_count: i64 = self.sqlite.storage().with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM memories
                 WHERE valid_to IS NULL AND (expires_at IS NULL OR datetime(expires_at) > datetime(?1))",
                rusqlite::params![now],
                |row| row.get(0),
            )?)
        })?;
        self.meilisearch.health_check_against_sqlite(live_count)
    }

    pub async fn run_full_sync(&self) -> Result<(), EngramError> {
        info!("Running full sync from SQLite to Meilisearch...");

        // 1. Get all live memories from SQLite using pagination to avoid OOM
        let mut offset = 0;
        let limit = 100;
        let run_started_at = chrono::Utc::now().timestamp();

        loop {
            let sqlite = self.sqlite.clone();
            let memories = tokio::task::spawn_blocking(move || {
                sqlite.list_memories(ListOptions {
                    limit: Some(limit),
                    offset: Some(offset),
                    include_archived: true,
                    sort_by: Some(SortField::UpdatedAt),
                    sort_order: Some(SortOrder::Desc),
                    ..Default::default()
                })
            })
            .await
            .map_err(|e| EngramError::Internal(e.to_string()))??;

            if memories.is_empty() {
                break;
            }

            let count = memories.len();

            // 2. Batched upsert to Meilisearch (offload blocking client call)
            let meili = self.meilisearch.clone();
            tokio::task::spawn_blocking(move || meili.index_memories(&memories))
                .await
                .map_err(|e| EngramError::Internal(e.to_string()))??;

            offset += limit;
            info!("Synced {} memories...", offset);

            if count < limit as usize {
                break;
            }
        }

        // 3. Reconcile orphans: list Meilisearch IDs BEFORE reading live SQLite IDs so concurrently
        // indexed documents committed after the snapshot are never misclassified as orphans.
        let meili = self.meilisearch.clone();
        let indexed_ids = tokio::task::spawn_blocking(move || meili.list_indexed_ids())
            .await
            .map_err(|e| EngramError::Internal(e.to_string()))??;

        let sqlite = self.sqlite.clone();
        let now_rfc3339 = chrono::Utc::now().to_rfc3339();
        let live_ids: HashSet<MemoryId> = tokio::task::spawn_blocking(move || {
            sqlite.storage().with_connection(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id FROM memories
                     WHERE valid_to IS NULL AND (expires_at IS NULL OR datetime(expires_at) > datetime(?1))",
                )?;
                let rows = stmt.query_map(rusqlite::params![now_rfc3339], |row| row.get(0))?;
                let mut ids = HashSet::new();
                for row in rows {
                    ids.insert(row?);
                }
                Ok(ids)
            })
        })
        .await
        .map_err(|e| EngramError::Internal(e.to_string()))??;

        let orphans: Vec<MemoryId> = indexed_ids
            .into_iter()
            .filter(|id| !live_ids.contains(id))
            .collect();
        if !orphans.is_empty() {
            let orphan_count = orphans.len();
            let meili = self.meilisearch.clone();
            tokio::task::spawn_blocking(move || meili.delete_memory_ids(&orphans))
                .await
                .map_err(|e| EngramError::Internal(e.to_string()))??;
            info!(
                "Removed {} orphaned/deleted memories from Meilisearch",
                orphan_count
            );
        }

        self.last_sync_timestamp
            .store(run_started_at, Ordering::Relaxed);
        info!("Full sync complete.");
        Ok(())
    }

    pub async fn run_incremental_sync(&self) -> Result<(), EngramError> {
        let last_sync = self.last_sync_timestamp.load(Ordering::Relaxed);
        if last_sync == 0 {
            return self.run_full_sync().await;
        }

        // Overlap by 1 second so updates/deletes sharing `run_started_at`'s second are never skipped.
        let since_ts = last_sync.saturating_sub(1);
        let since_rfc3339 = chrono::DateTime::from_timestamp(since_ts, 0)
            .unwrap_or_else(chrono::Utc::now)
            .to_rfc3339();
        let now_rfc3339 = chrono::Utc::now().to_rfc3339();
        let run_started_at = chrono::Utc::now().timestamp();
        let mut offset = 0;
        let limit = 100;
        let mut should_stop = false;

        loop {
            let sqlite = self.sqlite.clone();
            let memories = tokio::task::spawn_blocking(move || {
                sqlite.list_memories(ListOptions {
                    limit: Some(limit),
                    offset: Some(offset),
                    include_archived: true,
                    sort_by: Some(SortField::UpdatedAt),
                    sort_order: Some(SortOrder::Desc),
                    ..Default::default()
                })
            })
            .await
            .map_err(|e| EngramError::Internal(e.to_string()))??;

            if memories.is_empty() {
                break;
            }

            let mut batch = Vec::new();
            for memory in memories {
                if memory.updated_at.timestamp() < since_ts {
                    should_stop = true;
                    break;
                }
                batch.push(memory);
            }

            if !batch.is_empty() {
                let meili = self.meilisearch.clone();
                tokio::task::spawn_blocking(move || meili.index_memories(&batch))
                    .await
                    .map_err(|e| EngramError::Internal(e.to_string()))??;
            }

            if should_stop {
                break;
            }

            offset += limit;
        }

        // Propagate soft-deletes and expired memories into Meilisearch.
        let sqlite = self.sqlite.clone();
        let to_delete: Vec<MemoryId> = tokio::task::spawn_blocking(move || {
            sqlite.storage().with_connection(|conn| {
                let mut ids = HashSet::new();

                let mut deleted_stmt = conn.prepare(
                    "SELECT id FROM memories
                     WHERE valid_to IS NOT NULL AND datetime(valid_to) >= datetime(?1)",
                )?;
                let deleted_rows =
                    deleted_stmt.query_map(rusqlite::params![since_rfc3339], |row| row.get(0))?;
                for row in deleted_rows {
                    ids.insert(row?);
                }

                let mut expired_stmt = conn.prepare(
                    "SELECT id FROM memories
                     WHERE valid_to IS NULL AND expires_at IS NOT NULL
                       AND datetime(expires_at) <= datetime(?1)",
                )?;
                let expired_rows =
                    expired_stmt.query_map(rusqlite::params![now_rfc3339], |row| row.get(0))?;
                for row in expired_rows {
                    ids.insert(row?);
                }

                Ok(ids.into_iter().collect())
            })
        })
        .await
        .map_err(|e| EngramError::Internal(e.to_string()))??;

        if !to_delete.is_empty() {
            let delete_count = to_delete.len();
            let meili = self.meilisearch.clone();
            tokio::task::spawn_blocking(move || meili.delete_memory_ids(&to_delete))
                .await
                .map_err(|e| EngramError::Internal(e.to_string()))??;
            info!(
                "Removed {} soft-deleted/expired memories from Meilisearch",
                delete_count
            );
        }

        self.last_sync_timestamp
            .store(run_started_at, Ordering::Relaxed);
        Ok(())
    }
}
