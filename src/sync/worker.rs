//! Background sync worker with debouncing (RML-875)

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{interval, Instant};
use uuid::Uuid;

use super::cloud_outcome::{
    record_sync_outcome, RecordedSyncOutcome, SyncBookkeepingObservation, SyncTransferObservation,
};
use super::{CloudStorage, SyncDirection};
use crate::error::{EngramError, Result};
use crate::types::SyncStatus;

/// Commands for the sync worker
enum SyncCommand {
    /// Trigger a sync, optionally reporting its result to the caller.
    Sync {
        direction: SyncDirection,
        force: bool,
        completion: Option<CompletionSender>,
    },
    /// Mark data as dirty (triggers debounced sync)
    MarkDirty,
    /// Stop the worker
    Stop,
}

/// A queued push or pull. The ID correlates this in-process ticket with worker
/// logs and any terminal observation in [`super::get_sync_outcome`].
/// Queue acceptance is not persisted. The ID is not an idempotency key.
#[must_use = "a ticket confirms only queuing; wait for the transfer outcome"]
pub struct SyncTicket {
    id: Uuid,
    direction: SyncDirection,
    receiver: oneshot::Receiver<SyncCompletion>,
}

impl SyncTicket {
    /// Correlation ID for this operation.
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// Direction of the operation accepted by the queue.
    pub fn direction(&self) -> SyncDirection {
        self.direction
    }

    /// Wait for the worker's report. `None` means no outcome was received;
    /// reconcile before repeating the operation. Dropping the ticket or this
    /// future does not cancel a queued or running transfer.
    pub async fn wait(self) -> Option<SyncCompletion> {
        self.receiver.await.ok()
    }
}

/// What the worker observed, not a durable receipt.
pub struct SyncCompletion {
    /// Bytes reported on success. An error is not proof the destination was
    /// unchanged (e.g. an upload whose response was lost). Reconcile before
    /// repeating an uncertain transfer, and redact errors before logging them.
    pub transfer: Result<u64>,
    /// Result of updating the aggregate SQLite `sync_state` row at the end of
    /// the attempt. This is independent of the transfer result and of writing
    /// a local per-operation observation for [`super::get_sync_outcome`].
    pub bookkeeping: Result<()>,
}

struct CompletionSender {
    id: Uuid,
    sender: oneshot::Sender<SyncCompletion>,
}

/// Background sync worker
pub struct SyncWorker {
    sender: mpsc::Sender<SyncCommand>,
}

impl SyncWorker {
    /// Start the sync worker
    pub async fn start(
        db_path: PathBuf,
        cloud_uri: String,
        encrypt: bool,
        debounce_ms: u64,
        conn: Arc<Mutex<Connection>>,
    ) -> Result<Self> {
        let cloud = CloudStorage::from_uri(&cloud_uri, encrypt).await?;
        Ok(Self::start_with_cloud(db_path, cloud, debounce_ms, conn))
    }

    /// Start the worker around an already-constructed storage backend.
    ///
    /// Restart semantics: a previous process that died mid-sync leaves
    /// `sync_state.is_syncing = 1`; nothing is syncing now, so that flag is
    /// cleared and `last_error` records the interruption (see
    /// [`reset_interrupted_sync`]). This does not establish a transfer's
    /// outcome or resume an interrupted request. A subsequent `MarkDirty` or
    /// `Sync` initiates a separate operation.
    ///
    /// Retry policy for debounced pushes: a failed push is retried with
    /// exponential backoff (`debounce * 2^failures`, capped at
    /// [`MAX_BACKOFF`]) at most [`MAX_PUSH_ATTEMPTS`] times in a row, after
    /// which the worker stops retrying until the next `MarkDirty`. Explicit
    /// `Sync` commands are never retried automatically.
    pub(crate) fn start_with_cloud(
        db_path: PathBuf,
        cloud: CloudStorage,
        debounce_ms: u64,
        conn: Arc<Mutex<Connection>>,
    ) -> Self {
        let (sender, mut receiver) = mpsc::channel::<SyncCommand>(100);
        let debounce = Duration::from_millis(debounce_ms);

        {
            let guard = conn.lock();
            match reset_interrupted_sync(&guard) {
                Ok(true) => tracing::warn!("previous sync was interrupted; cleared is_syncing"),
                Ok(false) => {}
                Err(e) => warn_sync_state_write_failed("restart", SyncDirection::Push, None, &e),
            }
        }

        // Spawn worker task
        tokio::spawn(async move {
            let mut dirty = DirtyTracker::new(debounce);
            let tick = debounce.clamp(Duration::from_millis(10), Duration::from_secs(1));
            let mut check_interval = interval(tick);

            loop {
                tokio::select! {
                    Some(command) = receiver.recv() => {
                        match command {
                            SyncCommand::Sync { direction, force, completion } => {
                                let id = completion.as_ref().map(|report| report.id);
                                let outcome = Self::do_sync(&db_path, &cloud, &conn, direction, force, id).await;
                                dirty.on_explicit_sync(outcome.transfer.is_ok());
                                if let Some(report) = completion {
                                    let _ = report.sender.send(outcome);
                                }
                            }
                            SyncCommand::MarkDirty => {
                                dirty.mark_dirty(Instant::now());
                            }
                            SyncCommand::Stop => {
                                // Final sync before stopping
                                Self::do_sync(&db_path, &cloud, &conn, SyncDirection::Push, false, None).await;
                                break;
                            }
                        }
                    }
                    _ = check_interval.tick() => {
                        if dirty.is_due(Instant::now()) {
                            let outcome = Self::do_sync(&db_path, &cloud, &conn, SyncDirection::Push, false, None).await;
                            if outcome.transfer.is_ok() {
                                dirty.on_success();
                            } else if let RetryDecision::GiveUp = dirty.on_failure(Instant::now()) {
                                tracing::error!(
                                    "Sync push failed {} times in a row; not retrying until the next change",
                                    MAX_PUSH_ATTEMPTS
                                );
                            }
                        }
                    }
                }
            }

            tracing::info!("Sync worker stopped");
        });

        Self { sender }
    }

    /// Perform the actual sync operation
    async fn do_sync(
        db_path: &std::path::Path,
        cloud: &CloudStorage,
        conn: &Arc<Mutex<Connection>>,
        direction: SyncDirection,
        _force: bool,
        operation_id: Option<Uuid>,
    ) -> SyncCompletion {
        let started_at = Utc::now();

        if let Err(e) = {
            let conn = conn.lock();
            mark_sync_started(&conn)
        } {
            warn_sync_state_write_failed("start", direction, operation_id, &e);
        }

        let result = match direction {
            SyncDirection::Push => push_database(conn, db_path, cloud).await,
            SyncDirection::Pull => match refuse_live_database(conn, db_path) {
                Ok(()) => cloud.download(db_path).await.map(SyncReceipt::untracked),
                Err(e) => Err(e),
            },
            SyncDirection::Bidirectional => Err(bidirectional_unavailable()),
        };

        let completed_at = Utc::now();

        let (phase, bookkeeping) = match &result {
            Ok(receipt) => (
                "success",
                record_sync_success(&conn.lock(), &completed_at, receipt.snapshot.as_ref()),
            ),
            Err(_) if operation_id.is_some() => (
                "failure",
                record_sync_failure(&conn.lock(), "Tracked sync transfer did not report success"),
            ),
            Err(e) => ("failure", record_sync_failure(&conn.lock(), &e.to_string())),
        };
        if let Err(error) = &bookkeeping {
            warn_sync_state_write_failed(phase, direction, operation_id, error);
        }

        if let Some(id) = operation_id {
            let outcome = RecordedSyncOutcome {
                id,
                direction,
                transfer: if result.is_ok() {
                    SyncTransferObservation::ReportedSuccess
                } else {
                    SyncTransferObservation::SuccessNotReported
                },
                bookkeeping: if bookkeeping.is_ok() {
                    SyncBookkeepingObservation::Updated
                } else {
                    SyncBookkeepingObservation::UpdateFailed
                },
                started_at,
                completed_at,
            };
            if let Err(error) = record_sync_outcome(&conn.lock(), &outcome) {
                tracing::warn!(
                    operation_id = %id,
                    direction = ?direction,
                    error = crate::observability::redact::error_class(&error),
                    "Tracked sync outcome was not recorded"
                );
            }
        }

        match &result {
            Ok(receipt) => {
                tracing::info!(
                    operation_id = ?operation_id,
                    direction = ?direction,
                    bytes = receipt.bytes,
                    elapsed = ?(completed_at - started_at),
                    "Sync transfer completed"
                );
            }
            Err(e) => {
                tracing::error!(
                    operation_id = ?operation_id,
                    direction = ?direction,
                    error = %crate::observability::redact::redacted(e),
                    "Sync transfer did not report success"
                );
            }
        }
        SyncCompletion {
            transfer: result.map(|receipt| receipt.bytes),
            bookkeeping,
        }
    }

    /// Queue an explicit push or pull; success means the worker accepted the request.
    ///
    /// Bidirectional sync is rejected before queuing, even with `force`, because
    /// the worker cannot reconcile divergent local and remote snapshots.
    pub async fn sync(&self, direction: SyncDirection, force: bool) -> Result<()> {
        self.enqueue(SyncCommand::Sync {
            direction,
            force,
            completion: None,
        })
        .await
    }

    /// Queue an explicit push or pull and return a ticket for its result.
    /// Like [`Self::sync`], this acknowledges acceptance, not completion;
    /// the worker does not retry this request automatically.
    /// If the worker writes a terminal observation, it can be read by ID
    /// through [`super::get_sync_outcome`] even after reopening SQLite.
    pub async fn sync_tracked(&self, direction: SyncDirection, force: bool) -> Result<SyncTicket> {
        let id = Uuid::new_v4();
        let (sender, receiver) = oneshot::channel();
        self.enqueue(SyncCommand::Sync {
            direction,
            force,
            completion: Some(CompletionSender { id, sender }),
        })
        .await?;
        Ok(SyncTicket {
            id,
            direction,
            receiver,
        })
    }

    async fn enqueue(&self, command: SyncCommand) -> Result<()> {
        if matches!(
            command,
            SyncCommand::Sync {
                direction: SyncDirection::Bidirectional,
                ..
            }
        ) {
            return Err(bidirectional_unavailable());
        }
        self.sender
            .send(command)
            .await
            .map_err(|_| EngramError::Sync("Worker channel closed".to_string()))
    }

    /// Mark data as dirty (triggers debounced sync)
    pub async fn mark_dirty(&self) -> Result<()> {
        self.enqueue(SyncCommand::MarkDirty).await
    }

    /// Queue a stop, which attempts a separate final push before the worker exits.
    /// This reports queuing only and does not reconcile earlier requests.
    pub async fn stop(&self) -> Result<()> {
        self.enqueue(SyncCommand::Stop).await
    }
}

fn bidirectional_unavailable() -> EngramError {
    EngramError::Sync(
        "Bidirectional sync requires conflict reconciliation, which is not implemented; \
         select an authoritative copy before using Push or Pull"
            .to_string(),
    )
}

/// Longest wait between two automatic push retries.
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// Consecutive failed automatic pushes before the worker stops retrying.
pub(crate) const MAX_PUSH_ATTEMPTS: u32 = 5;

/// Whether to keep retrying after a failed automatic push.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RetryDecision {
    Retry,
    GiveUp,
}

/// Debounce + bounded-backoff state for automatic pushes. Pure (the clock is
/// passed in) so the retry policy is testable without a runtime.
pub(crate) struct DirtyTracker {
    debounce: Duration,
    dirty_since: Option<Instant>,
    failures: u32,
}

impl DirtyTracker {
    pub(crate) fn new(debounce: Duration) -> Self {
        Self {
            debounce,
            dirty_since: None,
            failures: 0,
        }
    }

    /// Local data changed: (re)start the quiet-period timer. Failures are kept,
    /// so a steady stream of changes cannot reset the backoff.
    pub(crate) fn mark_dirty(&mut self, now: Instant) {
        self.dirty_since = Some(now);
    }

    fn delay(&self) -> Duration {
        let factor = 1u32 << self.failures.min(16);
        self.debounce
            .saturating_mul(factor)
            .min(MAX_BACKOFF.max(self.debounce))
    }

    pub(crate) fn is_due(&self, now: Instant) -> bool {
        self.dirty_since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.delay())
    }

    pub(crate) fn clear(&mut self) {
        self.dirty_since = None;
    }

    /// Outcome of an explicit `Sync` command: success proves the remote works
    /// (backoff resets); failure only drops the pending marker, because explicit
    /// syncs are never retried automatically.
    pub(crate) fn on_explicit_sync(&mut self, ok: bool) {
        if ok {
            self.on_success();
        } else {
            self.clear();
        }
    }

    pub(crate) fn on_success(&mut self) {
        self.dirty_since = None;
        self.failures = 0;
    }

    pub(crate) fn on_failure(&mut self, now: Instant) -> RetryDecision {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= MAX_PUSH_ATTEMPTS {
            self.dirty_since = None;
            RetryDecision::GiveUp
        } else {
            self.dirty_since = Some(now);
            RetryDecision::Retry
        }
    }
}

fn live_connection_path(conn: &Arc<Mutex<Connection>>) -> Option<PathBuf> {
    conn.lock()
        .path()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn is_live_database(conn: &Arc<Mutex<Connection>>, db_path: &std::path::Path) -> bool {
    let Some(live) = live_connection_path(conn) else {
        return false; // in-memory connection: no file to protect
    };
    crate::storage::active_artifacts::is_same_sqlite_file(&live, db_path)
}

/// A pull replaces the target file by rename; doing that to the database this
/// worker's own connection has open (including hard links, sidecars, or `/dev/fd`
/// descriptor aliases) orphans the open connection and drops its locks (G1).
fn refuse_live_database(conn: &Arc<Mutex<Connection>>, db_path: &std::path::Path) -> Result<()> {
    if crate::storage::active_artifacts::is_descriptor_alias_path(db_path) {
        return Err(EngramError::Sync(format!(
            "refusing to pull over '{}': descriptor alias paths under /dev and /proc may alias the live database of this process",
            db_path.display()
        )));
    }
    if let Some(live) = live_connection_path(conn) {
        if crate::storage::active_artifacts::is_active_sqlite_artifact_for_db(&live, db_path) {
            return Err(EngramError::Sync(format!(
                "refusing to pull over '{}': it is the live database of this process (or one of its SQLite side files)",
                db_path.display()
            )));
        }
    }
    Ok(())
}

struct SyncReceipt {
    bytes: u64,
    snapshot: Option<SnapshotWatermark>,
}

impl SyncReceipt {
    fn untracked(bytes: u64) -> Self {
        Self {
            bytes,
            snapshot: None,
        }
    }
}

struct SnapshotWatermark {
    pending_changes: i64,
    previous_sync: Option<String>,
}

impl SnapshotWatermark {
    fn read(snapshot_path: &std::path::Path) -> Result<Self> {
        let conn = Connection::open_with_flags(snapshot_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(conn.query_row(
            "SELECT pending_changes, last_sync FROM sync_state WHERE id = 1",
            [],
            |row| {
                Ok(Self {
                    pending_changes: row.get(0)?,
                    previous_sync: row.get(1)?,
                })
            },
        )?)
    }
}

/// Push `db_path` to `cloud`. When `db_path` is the database that `conn` has
/// open, snapshot it via `VACUUM INTO` first so `CloudStorage::upload` never
/// opens/closes the live database file (preserving SQLite's POSIX locks and
/// capturing committed WAL frames, INVARIANTS #27).
async fn push_database(
    conn: &Arc<Mutex<Connection>>,
    db_path: &std::path::Path,
    cloud: &CloudStorage,
) -> Result<SyncReceipt> {
    if crate::storage::active_artifacts::is_descriptor_alias_path(db_path) {
        return Err(EngramError::Sync(format!(
            "refusing to push '{}': descriptor alias paths under /dev and /proc may alias the live database of this process",
            db_path.display()
        )));
    }
    if is_live_database(conn, db_path) {
        let dir = SyncSnapshotDir::create()?;
        let snapshot_path = dir.snapshot_path();
        let snapshot_str = snapshot_path.to_str().ok_or_else(|| {
            EngramError::InvalidInput(format!(
                "snapshot path '{}' is not valid UTF-8",
                snapshot_path.display()
            ))
        })?;
        {
            let guard = conn.lock();
            guard.execute("VACUUM INTO ?1", [snapshot_str])?;
        }
        // Read the watermark from the frozen copy, not the live connection:
        // independent writers can commit during or after VACUUM INTO.
        let snapshot = SnapshotWatermark::read(&snapshot_path)?;
        let bytes = cloud.upload(&snapshot_path).await?;
        Ok(SyncReceipt {
            bytes,
            snapshot: Some(snapshot),
        })
    } else {
        if let Some(live) = live_connection_path(conn) {
            if crate::storage::active_artifacts::is_active_sqlite_artifact_for_db(&live, db_path) {
                return Err(EngramError::Sync(format!(
                    "refusing to push '{}': it is an active SQLite side file of the live database",
                    db_path.display()
                )));
            }
        }
        cloud.upload(db_path).await.map(SyncReceipt::untracked)
    }
}

struct SyncSnapshotDir(PathBuf);

impl SyncSnapshotDir {
    fn create() -> Result<Self> {
        let raw_dir = std::env::temp_dir().join(format!(
            "engram-sync-snapshot-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&raw_dir)?;
        let canonical = std::fs::canonicalize(&raw_dir).unwrap_or(raw_dir);
        Ok(Self(canonical))
    }

    fn snapshot_path(&self) -> PathBuf {
        self.0.join("snapshot.db")
    }
}

impl Drop for SyncSnapshotDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const MAX_SYNC_LAST_ERROR_BYTES: usize = 1024;
const INTERRUPTED_SYNC_MSG: &str = "previous sync was interrupted before completing";
const INTERRUPTED_SYNC_SUFFIX: &str = "; previous sync was interrupted before completing";

fn cap_sync_error(msg: &str) -> &str {
    crate::text_util::truncate_bytes(msg, MAX_SYNC_LAST_ERROR_BYTES)
}

fn format_interrupted_last_error(existing: Option<&str>) -> String {
    let base = existing.unwrap_or("").trim();
    if base.is_empty() || base == INTERRUPTED_SYNC_MSG {
        return INTERRUPTED_SYNC_MSG.to_string();
    }
    let mut stripped = base;
    while let Some(s) = stripped.strip_suffix(INTERRUPTED_SYNC_SUFFIX) {
        stripped = s.trim_end();
    }
    if stripped.is_empty() || stripped == INTERRUPTED_SYNC_MSG {
        return INTERRUPTED_SYNC_MSG.to_string();
    }
    let max_prefix = MAX_SYNC_LAST_ERROR_BYTES.saturating_sub(INTERRUPTED_SYNC_SUFFIX.len());
    let capped_prefix = crate::text_util::truncate_bytes(stripped, max_prefix).trim_end();
    if capped_prefix.is_empty() {
        INTERRUPTED_SYNC_MSG.to_string()
    } else {
        format!("{capped_prefix}{INTERRUPTED_SYNC_SUFFIX}")
    }
}

/// Clear a stale `is_syncing` flag left by a process that died mid-sync.
/// Returns whether a stale flag was found. `last_error` records it in a
/// deduplicated, byte-bounded form (`<= 1024` UTF-8 bytes) so repeated
/// crash-loop restarts cannot grow `sync_state.last_error` without bound.
pub(crate) fn reset_interrupted_sync(conn: &Connection) -> Result<bool> {
    conn.execute_batch("SAVEPOINT sp_reset_interrupted_sync")?;
    let outcome: Result<bool> = (|| {
        let row: Option<Option<String>> = conn
            .query_row(
                "SELECT last_error FROM sync_state WHERE id = 1 AND is_syncing = 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(existing) = row else {
            return Ok(false);
        };
        let next_error = format_interrupted_last_error(existing.as_deref());
        let changed = conn.execute(
            "UPDATE sync_state SET is_syncing = 0, last_error = ?1 WHERE id = 1 AND is_syncing = 1",
            params![next_error],
        )?;
        Ok(changed > 0)
    })();
    match outcome {
        Ok(val) => {
            conn.execute_batch("RELEASE SAVEPOINT sp_reset_interrupted_sync")?;
            Ok(val)
        }
        Err(err) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT sp_reset_interrupted_sync; RELEASE SAVEPOINT sp_reset_interrupted_sync",
            );
            Err(err)
        }
    }
}

fn mark_sync_started(conn: &Connection) -> Result<()> {
    sync_state_write_result(conn.execute("UPDATE sync_state SET is_syncing = 1 WHERE id = 1", [])?)
}

fn record_sync_success(
    conn: &Connection,
    completed_at: &DateTime<Utc>,
    snapshot: Option<&SnapshotWatermark>,
) -> Result<()> {
    // Only a snapshot of this database proves its pending changes were sent.
    // If another sync already changed last_sync, don't subtract the same
    // changes again: keeping a conservative pending count is safer.
    sync_state_write_result(conn.execute(
        "UPDATE sync_state SET
            is_syncing = 0,
            last_sync = ?1,
            pending_changes = CASE WHEN last_sync IS ?2
                THEN MAX(0, pending_changes - ?3) ELSE pending_changes END,
            last_error = NULL
         WHERE id = 1",
        params![
            completed_at.to_rfc3339(),
            snapshot.and_then(|watermark| watermark.previous_sync.as_deref()),
            snapshot.map_or(0, |watermark| watermark.pending_changes),
        ],
    )?)
}

fn record_sync_failure(conn: &Connection, error_message: &str) -> Result<()> {
    let capped = cap_sync_error(error_message);
    sync_state_write_result(conn.execute(
        "UPDATE sync_state SET
            is_syncing = 0,
            last_error = ?
         WHERE id = 1",
        params![capped],
    )?)
}

fn sync_state_write_result(updated: usize) -> Result<()> {
    if updated == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows.into());
    }
    Ok(())
}

fn warn_sync_state_write_failed(
    phase: &'static str,
    direction: SyncDirection,
    operation_id: Option<Uuid>,
    error: &EngramError,
) {
    tracing::warn!(
        phase = phase,
        direction = ?direction,
        operation_id = ?operation_id,
        error = %crate::observability::redact::redacted(error),
        "sync_state bookkeeping write failed"
    );
}

/// Get current sync status from database
pub fn get_sync_status(conn: &Connection) -> Result<SyncStatus> {
    let row = conn.query_row(
        "SELECT pending_changes, last_sync, last_error, is_syncing FROM sync_state WHERE id = 1",
        [],
        |row| {
            let pending: i64 = row.get(0)?;
            let last_sync: Option<String> = row.get(1)?;
            let last_error: Option<String> = row.get(2)?;
            let is_syncing: i32 = row.get(3)?;

            Ok(SyncStatus {
                pending_changes: pending,
                last_sync: last_sync.and_then(|s| {
                    chrono::DateTime::parse_from_rfc3339(&s)
                        .map(|dt| dt.with_timezone(&Utc))
                        .ok()
                }),
                last_error,
                is_syncing: is_syncing != 0,
            })
        },
    )?;

    Ok(row)
}

/// Increment pending changes counter
#[allow(dead_code)]
pub fn increment_pending_changes(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE sync_state SET pending_changes = pending_changes + 1 WHERE id = 1",
        [],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_state_helpers_return_errors_when_table_is_missing() {
        // Given: an empty database with no sync_state table.
        let conn = Connection::open_in_memory().expect("test opens in-memory database");

        // When/Then: every bookkeeping write returns the database error.
        assert_bookkeeping_writes_fail(&conn);
    }

    #[test]
    fn sync_state_helpers_return_errors_when_table_is_broken() {
        // Given: a malformed sync_state table missing the columns workers update.
        let conn = Connection::open_in_memory().expect("test opens in-memory database");
        conn.execute("CREATE TABLE sync_state (id INTEGER PRIMARY KEY)", [])
            .expect("test setup creates malformed sync_state");
        conn.execute("INSERT INTO sync_state (id) VALUES (1)", [])
            .expect("test setup inserts malformed sync_state row");

        // When/Then: missing columns make each bookkeeping helper fail visibly.
        assert_bookkeeping_writes_fail(&conn);
    }

    fn assert_bookkeeping_writes_fail(conn: &Connection) {
        let completed_at = Utc::now();
        let results = [
            mark_sync_started(conn),
            record_sync_success(conn, &completed_at, None),
            record_sync_failure(conn, "network failure"),
        ];

        for result in results {
            assert!(matches!(result, Err(EngramError::Database(_))));
        }
    }

    #[test]
    fn bookkeeping_failure_log_omits_error_text() {
        // Given: a sync error whose text embeds a secret (remote error body).
        use crate::observability::test_capture::{assert_logs_exclude, captured, install};
        install();
        const SECRET: &str = "sync-error-sentinel-wt12-91c4";
        let err = EngramError::Sync(format!("remote said token={SECRET}"));

        // When: the worker logs the failed bookkeeping write for a tracked push.
        let id = Uuid::new_v4();
        warn_sync_state_write_failed("success", SyncDirection::Push, Some(id), &err);

        // Then: the event can be correlated, and emits the error class, never the text.
        let logs = captured();
        assert!(logs.contains("sync_state bookkeeping write failed"));
        assert!(logs.contains(&id.to_string()));
        assert_logs_exclude(&[SECRET]);
    }

    #[test]
    fn reset_interrupted_sync_deduplicates_and_bounds_last_error_across_crash_loops() {
        let conn = Connection::open_in_memory().expect("in-memory db");
        conn.execute_batch(
            "CREATE TABLE sync_state (
                id INTEGER PRIMARY KEY,
                pending_changes INTEGER NOT NULL DEFAULT 0,
                last_sync TEXT,
                last_error TEXT,
                is_syncing INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO sync_state (id, is_syncing, last_error) VALUES (1, 1, NULL);",
        )
        .unwrap();

        assert!(reset_interrupted_sync(&conn).unwrap());
        let first = get_sync_status(&conn).unwrap().last_error.unwrap();
        assert_eq!(first, INTERRUPTED_SYNC_MSG);

        // Simulate 25 crash-loop restarts without an intervening success.
        for _ in 0..25 {
            mark_sync_started(&conn).unwrap();
            assert!(reset_interrupted_sync(&conn).unwrap());
        }
        let after_loop = get_sync_status(&conn).unwrap().last_error.unwrap();
        assert_eq!(after_loop, INTERRUPTED_SYNC_MSG);

        // Now record an oversized multibyte error and simulate repeated crash-loop restarts.
        let huge = format!("falha S3: {}", "é😀".repeat(600));
        record_sync_failure(&conn, &huge).unwrap();
        let recorded = get_sync_status(&conn).unwrap().last_error.unwrap();
        assert!(recorded.len() <= MAX_SYNC_LAST_ERROR_BYTES);

        for _ in 0..10 {
            mark_sync_started(&conn).unwrap();
            assert!(reset_interrupted_sync(&conn).unwrap());
        }
        let bounded = get_sync_status(&conn).unwrap().last_error.unwrap();
        assert!(bounded.len() <= MAX_SYNC_LAST_ERROR_BYTES);
        assert!(bounded.ends_with(INTERRUPTED_SYNC_SUFFIX));
        assert_eq!(
            bounded.matches(INTERRUPTED_SYNC_MSG).count(),
            1,
            "interrupted suffix must never stack more than once"
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuse_live_database_rejects_hard_links_sidecars_and_descriptor_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("live.db");
        let conn = Arc::new(Mutex::new(Connection::open(&db_path).unwrap()));
        conn.lock()
            .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);")
            .unwrap();

        let hard_link = dir.path().join("live-hardlink.db");
        std::fs::hard_link(&db_path, &hard_link).unwrap();
        let wal_sidecar = dir.path().join("live.db-wal");
        let shm_sidecar = dir.path().join("live.db-shm");

        for forbidden in [
            db_path.as_path(),
            hard_link.as_path(),
            wal_sidecar.as_path(),
            shm_sidecar.as_path(),
            std::path::Path::new("/dev/fd/0"),
        ] {
            let err = refuse_live_database(&conn, forbidden)
                .expect_err("must refuse pulling over live DB or aliases");
            assert!(
                err.to_string().contains("live database"),
                "unexpected error for {}: {err}",
                forbidden.display()
            );
        }

        let unrelated = dir.path().join("other.db");
        assert!(refuse_live_database(&conn, &unrelated).is_ok());
    }
}
