//! Database connection management with WAL mode support (RML-874)
//!
//! Implements SQLite connection pooling with configurable storage modes
//! for both local (WAL) and cloud-safe (DELETE journal) operation.

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::db::DbConnectionExt;
use super::migrations::run_migrations;
use crate::error::{EngramError, Result};
use crate::types::{CompactOp, CompactReport, StorageConfig, StorageMode};

/// Upper bound for retrying a journal-mode switch that reports SQLITE_BUSY.
const JOURNAL_MODE_RETRY_BUDGET: Duration = Duration::from_secs(30);

/// Longest pause between journal-mode switch attempts.
const JOURNAL_MODE_MAX_BACKOFF: Duration = Duration::from_millis(100);

/// Maximum number of connection drop-and-reopen retries when concurrent `-shm`
/// unlinking by a peer process triggers SQLite's read-only shared-memory
/// fallback (`SQLITE_READONLY` / `SQLITE_CANTOPEN`) on connection open.
const MAX_SHM_READONLY_OPEN_RETRIES: usize = 8;

/// Brief pause between `-shm` read-only reopen attempts.
const SHM_READONLY_RETRY_BACKOFF: Duration = Duration::from_millis(2);

/// Returns `true` when `err` is a SQLite `SQLITE_READONLY` failure (including
/// extended codes such as `SQLITE_READONLY_CANTINIT` / `SQLITE_READONLY_RECOVERY`
/// which map to `ErrorCode::ReadOnly`).
fn is_readonly_sqlite_error(err: &EngramError) -> bool {
    matches!(
        err,
        EngramError::Database(rusqlite::Error::SqliteFailure(ffi_err, _))
            if ffi_err.code == rusqlite::ErrorCode::ReadOnly
    )
}

/// Returns `true` when `err` is retryable during initial WAL `-shm` setup
/// (`ErrorCode::ReadOnly` or `ErrorCode::CannotOpen` caused by a concurrent
/// last-closer unlinking `-shm` / `-wal`).
fn is_retryable_shm_open_error(err: &EngramError) -> bool {
    is_readonly_sqlite_error(err)
        || matches!(
            err,
            EngramError::Database(rusqlite::Error::SqliteFailure(ffi_err, _))
                if ffi_err.code == rusqlite::ErrorCode::CannotOpen
        )
}

/// Run `open_attempt`, retrying up to `MAX_SHM_READONLY_OPEN_RETRIES` times if
/// SQLite reports `ErrorCode::ReadOnly` or `ErrorCode::CannotOpen` while
/// initializing WAL shared memory. Each failed attempt drops its `Connection`
/// before returning `Err`, releasing any process-wide read-only `unixShmNode`
/// when no other connection holds the inode.
fn open_with_shm_readonly_retry<T, F>(db_path: &Path, mut open_attempt: F) -> Result<T>
where
    F: FnMut(usize) -> Result<T>,
{
    let mut attempt = 0;
    loop {
        match open_attempt(attempt) {
            Ok(value) => return Ok(value),
            Err(err)
                if is_retryable_shm_open_error(&err) && attempt < MAX_SHM_READONLY_OPEN_RETRIES =>
            {
                attempt += 1;
                tracing::debug!(
                    path = %crate::observability::redact::path_label(db_path),
                    attempt,
                    max_retries = MAX_SHM_READONLY_OPEN_RETRIES,
                    error = %err,
                    "SQLite connection open hit transient read-only/cantopen state; dropping connection and retrying"
                );
                std::thread::sleep(SHM_READONLY_RETRY_BACKOFF);
            }
            Err(err) if is_readonly_sqlite_error(&err) => {
                return Err(EngramError::Storage(format!(
                    "SQLite WAL shared-memory (-shm) state is read-only for '{}' after {} retries: {err}",
                    db_path.display(),
                    MAX_SHM_READONLY_OPEN_RETRIES
                )));
            }
            Err(err) => return Err(err),
        }
    }
}

/// Set `PRAGMA journal_mode`, retrying on SQLITE_BUSY/LOCKED within a bound.
///
/// SQLite may return SQLITE_BUSY for a journal-mode change without consulting
/// the busy handler (for example while another connection is opening or
/// migrating the same file), so `busy_timeout` alone is not enough.
fn set_journal_mode_with_retry(conn: &Connection, mode: &'static str) -> Result<()> {
    let deadline = Instant::now() + JOURNAL_MODE_RETRY_BUDGET;
    let mut backoff = Duration::from_millis(5);
    let sql = format!("PRAGMA journal_mode={mode}");
    loop {
        match conn.query_row(&sql, [], |row| row.get::<_, String>(0)) {
            Ok(_) => return Ok(()),
            Err(err)
                if crate::observability::redact::is_sqlite_busy(&err)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(JOURNAL_MODE_MAX_BACKOFF);
            }
            Err(err) => return Err(err.into()),
        }
    }
}

/// Sample SQLite's per-connection total_changes counter.
fn connection_total_changes(conn: &Connection) -> i64 {
    // SAFETY: `conn` is a live, valid SQLite connection handle.
    // `sqlite3_total_changes64` reads SQLite's per-connection change counter
    // without retaining the handle pointer or mutating SQLite internal state.
    unsafe { rusqlite::ffi::sqlite3_total_changes64(conn.handle()) }
}

#[cfg(unix)]
const SQLITE_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const ENGRAM_OWNED_DIR_MODE: u32 = 0o700;

/// Serializes database file preparation and opening within this process.
static DATABASE_OPEN_LOCK: Mutex<()> = Mutex::new(());

/// Storage engine wrapping SQLite with connection pooling
pub struct Storage {
    config: StorageConfig,
    conn: Arc<Mutex<Connection>>,
    read_only: bool,
    // Declared AFTER `conn` so SQLite closes its descriptor before the
    // process-wide active-artifact registration is removed on drop (Invariant #27).
    _active_db: Arc<Option<super::active_artifacts::ActiveDbRegistration>>,
}

/// Connection pool for concurrent access
pub struct StoragePool {
    config: StorageConfig,
    pool: Vec<Arc<Mutex<Connection>>>,
    next: std::sync::atomic::AtomicUsize,
    // Declared AFTER `pool` so every pooled connection closes before unregistering.
    _active_db: Option<super::active_artifacts::ActiveDbRegistration>,
}

impl Storage {
    /// Open or create a database with the given configuration
    pub fn open(config: StorageConfig) -> Result<Self> {
        let active_db = super::active_artifacts::register_active_database(&config.db_path);
        let conn = Self::create_connection(&config)?;

        // Run migrations
        run_migrations(&conn)?;
        Self::reassert_sqlite_artifact_permissions_for_config(&config)?;

        let conn_arc = Arc::new(Mutex::new(conn));
        if let Some(ref reg) = active_db {
            reg.attach_connection(&conn_arc);
            reg.refresh_inodes();
        }

        Ok(Self {
            config,
            conn: conn_arc,
            read_only: false,
            _active_db: Arc::new(active_db),
        })
    }

    /// Open an existing database strictly read-only without running migrations,
    /// modifying `journal_mode`, probing write locks, or mutating file modes,
    /// while still registering active-database tracking (Invariant #27).
    #[doc(hidden)]
    pub fn open_readonly(config: StorageConfig) -> Result<Self> {
        let active_db = super::active_artifacts::register_active_database(&config.db_path);
        let conn = Self::create_readonly_connection(&config)?;

        let conn_arc = Arc::new(Mutex::new(conn));
        if let Some(ref reg) = active_db {
            reg.attach_connection(&conn_arc);
            reg.refresh_inodes();
        }

        Ok(Self {
            config,
            conn: conn_arc,
            read_only: true,
            _active_db: Arc::new(active_db),
        })
    }

    fn create_readonly_connection(config: &StorageConfig) -> Result<Connection> {
        if config.db_path == ":memory:" {
            return Err(crate::error::EngramError::InvalidInput(
                "open_readonly requires an existing filesystem database path".to_string(),
            ));
        }
        ensure_filesystem_database_supported()?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        #[cfg(unix)]
        let flags = flags | OpenFlags::SQLITE_OPEN_NOFOLLOW;

        let db_path = Path::new(&config.db_path);
        #[cfg(unix)]
        let open_path = database_open_path(db_path)?;
        #[cfg(not(unix))]
        let open_path = db_path;

        let conn = Connection::open_with_flags(open_path, flags)?;
        conn.execute_batch(
            "PRAGMA busy_timeout=30000; PRAGMA query_only=ON; PRAGMA foreign_keys=ON;",
        )?;

        // Verify schema_version read-only without creating or mutating tables.
        let version: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_version",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if version > super::migrations::SCHEMA_VERSION {
            return Err(crate::error::EngramError::Storage(format!(
                "Database schema version {} is newer than supported version {}",
                version,
                super::migrations::SCHEMA_VERSION
            )));
        }

        Ok(conn)
    }

    /// Open with default configuration (in-memory for testing)
    pub fn open_in_memory() -> Result<Self> {
        let config = StorageConfig {
            db_path: ":memory:".to_string(),
            storage_mode: StorageMode::Local,
            cloud_uri: None,
            encrypt_cloud: false,
            confidence_half_life_days: 30.0,
            auto_sync: false,
            sync_debounce_ms: 5000,
        };
        Self::open(config)
    }

    /// Create a new connection with appropriate pragmas
    fn create_connection(config: &StorageConfig) -> Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        #[cfg(unix)]
        let flags = flags | OpenFlags::SQLITE_OPEN_NOFOLLOW;

        let conn = if config.db_path == ":memory:" {
            let conn = Connection::open_in_memory()?;
            Self::configure_pragmas(&conn, config.storage_mode)?;
            conn
        } else {
            ensure_filesystem_database_supported()?;
            // Serialize file preparation and SQLite's open within the process
            // so no connection opens a brand-new database file while
            // `prepare_database_file` still holds its creation descriptor (G1),
            // and so a macOS `-shm` read-only fallback retry can drop the
            // connection and release `unixShmNode` before another in-process
            // thread pins it.
            let _open_guard = DATABASE_OPEN_LOCK.lock();
            let db_path = Path::new(&config.db_path);
            prepare_database_path(db_path)?;
            open_with_shm_readonly_retry(db_path, |_attempt| {
                #[cfg(unix)]
                prepare_database_file(db_path)?;
                #[cfg(unix)]
                let open_path = database_open_path(db_path)?;
                #[cfg(not(unix))]
                let open_path = db_path;
                let conn = Connection::open_with_flags(open_path, flags)?;
                // Configure based on storage mode (RML-874, RML-900)
                Self::configure_pragmas(&conn, config.storage_mode)?;
                if config.storage_mode == StorageMode::Local {
                    // Force SQLite to open/map the `-shm` file in read-write mode
                    // immediately while holding `DATABASE_OPEN_LOCK`. On macOS, a
                    // concurrent last-closer unlinking `-shm` can cause
                    // `unixOpenSharedMemory` (`O_RDWR | O_CREAT`) to fail with
                    // `ENOENT` and fall back to `O_RDONLY`, poisoning the
                    // process-wide `unixShmNode`. Probing with an immediate
                    // write transaction detects `SQLITE_READONLY` now so dropping
                    // `conn` releases `unixShmNode` before returning the connection.
                    conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")?;
                }
                Ok(conn)
            })?
        };

        Self::reassert_sqlite_artifact_permissions_for_config(config)?;

        Ok(conn)
    }

    /// Configure SQLite pragmas based on storage mode
    ///
    /// Local mode (RML-874): WAL for performance and crash recovery
    /// Cloud-safe mode (RML-900): DELETE journal for cloud sync compatibility
    fn configure_pragmas(conn: &Connection, mode: StorageMode) -> Result<()> {
        match mode {
            StorageMode::Local => {
                // WAL mode for better concurrency and crash recovery
                conn.execute_batch("PRAGMA busy_timeout=30000;")?;
                set_journal_mode_with_retry(conn, "WAL")?;
                conn.execute_batch(
                    r#"
                    PRAGMA synchronous=NORMAL;
                    PRAGMA wal_autocheckpoint=1000;
                    PRAGMA cache_size=-64000;
                    PRAGMA temp_store=MEMORY;
                    PRAGMA mmap_size=268435456;
                    PRAGMA foreign_keys=ON;
                    "#,
                )?;
            }
            StorageMode::CloudSafe => {
                // Single-file mode for cloud sync (Dropbox, OneDrive, iCloud)
                conn.execute_batch("PRAGMA busy_timeout=30000;")?;
                set_journal_mode_with_retry(conn, "DELETE")?;
                conn.execute_batch(
                    r#"
                    PRAGMA synchronous=FULL;
                    PRAGMA cache_size=-32000;
                    PRAGMA temp_store=MEMORY;
                    PRAGMA foreign_keys=ON;
                    "#,
                )?;
            }
        }
        Ok(())
    }

    /// Get a reference to the connection (for single-threaded use).
    ///
    /// Because `MutexGuard<'_, Connection>` implements `DerefMut`, safe Rust
    /// callers can extract raw ownership of the underlying on-disk `Connection`
    /// (for example via `std::mem::replace`) and keep it alive after `Storage`
    /// drops. Conservatively mark the active database as having an escaped
    /// handle for the process lifetime (Invariant #27); scoped
    /// [`Storage::with_connection`] and [`Storage::with_transaction`] calls
    /// continue to unregister cleanly on drop.
    pub fn connection(&self) -> parking_lot::MutexGuard<'_, Connection> {
        if let Some(ref reg) = *self._active_db {
            reg.mark_escaped_handle();
        }
        self.conn.lock()
    }

    /// Execute a function with the connection
    pub fn with_connection<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let mut f = Some(f);
        let mut res = None;
        self.with_connection_dyn(&mut |conn| {
            let func = f.take().expect("closure runs exactly once");
            let output = func(conn)?;
            res = Some(output);
            Ok(())
        })?;
        Ok(res.expect("closure must run"))
    }

    fn with_connection_dyn(&self, f: &mut dyn FnMut(&Connection) -> Result<()>) -> Result<()> {
        crate::observability::record_storage_operation();
        let (result, writes_occurred) = {
            let conn = self.conn.lock();
            let before = connection_total_changes(&conn);
            let res = f(&conn);
            let after = connection_total_changes(&conn);
            (res, before != after)
        };
        self.reassert_permissions_after_connection(result, writes_occurred)
    }

    /// Execute a function with a transaction
    pub fn with_transaction<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let mut f = Some(f);
        let mut res = None;
        self.with_transaction_dyn(&mut |conn| {
            let func = f.take().expect("closure runs exactly once");
            let output = func(conn)?;
            res = Some(output);
            Ok(())
        })?;
        Ok(res.expect("closure must run"))
    }

    fn with_transaction_dyn(&self, f: &mut dyn FnMut(&Connection) -> Result<()>) -> Result<()> {
        crate::observability::record_storage_operation();
        let result = {
            let mut conn = self.conn.lock();
            // IMMEDIATE takes the write lock up front, so a concurrent writer
            // (another process) makes us wait up to busy_timeout. A DEFERRED
            // transaction that reads first gets SQLITE_BUSY immediately on the
            // read->write upgrade, without the busy handler.
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            match f(&tx) {
                Ok(()) => tx.commit().map_err(Into::into),
                Err(err) => Err(err),
            }
        };
        self.reassert_sqlite_artifact_permissions_after(result)
    }

    /// Get current storage mode
    pub fn storage_mode(&self) -> StorageMode {
        self.config.storage_mode
    }

    /// Get database path
    pub fn db_path(&self) -> &str {
        &self.config.db_path
    }

    /// Check if database is in a cloud-synced folder
    pub fn is_in_cloud_folder(&self) -> bool {
        let path = self.config.db_path.to_lowercase();
        path.contains("dropbox")
            || path.contains("onedrive")
            || path.contains("icloud")
            || path.contains("google drive")
    }

    /// Get warning if storage mode doesn't match folder type
    pub fn storage_mode_warning(&self) -> Option<String> {
        if self.is_in_cloud_folder() && self.config.storage_mode == StorageMode::Local {
            Some(format!(
                "WARNING: Database '{}' appears to be in a cloud-synced folder. \
                WAL mode may cause corruption. Consider:\n\
                1. Set ENGRAM_STORAGE_MODE=cloud-safe\n\
                2. Move database to a local folder with backup sync",
                self.config.db_path
            ))
        } else {
            None
        }
    }

    /// Checkpoint WAL file (for local mode)
    pub fn checkpoint(&self) -> Result<()> {
        if self.config.storage_mode == StorageMode::Local {
            let conn = self.conn.lock();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        self.reassert_sqlite_artifact_permissions()?;
        Ok(())
    }

    /// Get database size in bytes
    pub fn db_size(&self) -> Result<i64> {
        let conn = self.conn.lock();
        let size: i64 = conn.query_scalar_0(
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
        )?;
        Ok(size)
    }

    /// Vacuum the database to reclaim space
    pub fn vacuum(&self) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute_batch("VACUUM;")?;
        drop(conn);
        self.reassert_sqlite_artifact_permissions()?;
        Ok(())
    }

    /// Build a storage compaction report (issue #22).
    ///
    /// With `apply = false` (dry-run) nothing is mutated. With `apply = true`,
    /// completed/failed embedding-queue rows are pruned, the WAL is
    /// checkpointed, and the database is VACUUMed — but VACUUM runs only when
    /// there is enough free disk space for the rewrite.
    pub fn compact(&self, apply: bool) -> Result<CompactReport> {
        let conn = self.conn.lock();

        let page_size: i64 = conn.query_scalar_0("PRAGMA page_size").unwrap_or(0);
        let page_count: i64 = conn.query_scalar_0("PRAGMA page_count").unwrap_or(0);
        let freelist_count: i64 = conn.query_scalar_0("PRAGMA freelist_count").unwrap_or(0);
        let db_size_bytes = page_size.saturating_mul(page_count);
        let reclaimable_bytes = page_size.saturating_mul(freelist_count);

        let queue_complete_prunable: i64 = conn
            .query_scalar_0("SELECT COUNT(*) FROM embedding_queue WHERE status = 'complete'")
            .unwrap_or(0);
        let queue_failed_prunable: i64 = conn
            .query_scalar_0("SELECT COUNT(*) FROM embedding_queue WHERE status = 'failed'")
            .unwrap_or(0);
        let orphan_embeddings: i64 = conn
            .query_scalar_0(
                "SELECT COUNT(*) FROM embeddings WHERE memory_id NOT IN (SELECT id FROM memories)",
            )
            .unwrap_or(0);

        let sidecar = |suffix: &str| -> i64 {
            if self.config.db_path == ":memory:" {
                return 0;
            }
            std::fs::metadata(format!("{}{}", self.config.db_path, suffix))
                .map(|m| m.len() as i64)
                .unwrap_or(0)
        };
        let wal_bytes = sidecar("-wal");
        let shm_bytes = sidecar("-shm");

        let is_in_memory = self.config.db_path == ":memory:";
        let free_space = available_disk_bytes(&self.config.db_path);
        let free_space_bytes = free_space.unwrap_or(-1);
        // VACUUM rewrites the DB into a temp file plus transient journal/WAL overhead.
        let required_free_bytes = db_size_bytes.saturating_mul(2);
        let vacuum_safe =
            is_in_memory || matches!(free_space, Some(free) if free >= required_free_bytes);

        let mut operations = Vec::new();

        let mut prune_complete = CompactOp {
            name: "prune_complete_queue".to_string(),
            candidates: queue_complete_prunable,
            applied: false,
            skipped_reason: None,
        };
        if apply {
            // DELETE of zero rows is a harmless no-op; running it unconditionally
            // in apply mode lets the operation report as applied rather than dry-run.
            conn.execute("DELETE FROM embedding_queue WHERE status = 'complete'", [])?;
            prune_complete.applied = true;
        }
        operations.push(prune_complete);

        let mut prune_failed = CompactOp {
            name: "prune_failed_queue".to_string(),
            candidates: queue_failed_prunable,
            applied: false,
            skipped_reason: None,
        };
        if apply {
            conn.execute("DELETE FROM embedding_queue WHERE status = 'failed'", [])?;
            prune_failed.applied = true;
        }
        operations.push(prune_failed);

        let mut checkpoint = CompactOp {
            name: "checkpoint_wal".to_string(),
            candidates: wal_bytes,
            applied: false,
            skipped_reason: None,
        };
        if apply {
            if self.config.storage_mode == StorageMode::Local {
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
                checkpoint.applied = true;
            } else {
                checkpoint.skipped_reason = Some("not in local/WAL mode".to_string());
            }
        }
        operations.push(checkpoint);

        let mut vacuum = CompactOp {
            name: "vacuum".to_string(),
            candidates: reclaimable_bytes,
            applied: false,
            skipped_reason: None,
        };
        if apply {
            if vacuum_safe {
                conn.execute_batch("VACUUM;")?;
                vacuum.applied = true;
            } else {
                vacuum.skipped_reason = Some(match free_space {
                    Some(free) => {
                        format!(
                            "insufficient free space: {free} available, need >= {required_free_bytes}"
                        )
                    }
                    None => "free space could not be determined".to_string(),
                });
            }
        }
        operations.push(vacuum);

        if apply {
            drop(conn);
            self.reassert_sqlite_artifact_permissions()?;
        }

        Ok(CompactReport {
            applied: apply,
            db_size_bytes,
            wal_bytes,
            shm_bytes,
            freelist_count,
            reclaimable_bytes,
            queue_complete_prunable,
            queue_failed_prunable,
            orphan_embeddings,
            free_space_bytes,
            vacuum_safe,
            operations,
        })
    }

    /// Get configuration
    pub fn config(&self) -> &StorageConfig {
        &self.config
    }

    fn reassert_permissions_after_connection(
        &self,
        result: Result<()>,
        writes_occurred: bool,
    ) -> Result<()> {
        if self.read_only {
            return result;
        }
        Self::reassert_permissions_after_connection_for_config(
            &self.config,
            result,
            writes_occurred,
        )
    }

    fn reassert_permissions_after_connection_for_config(
        config: &StorageConfig,
        result: Result<()>,
        writes_occurred: bool,
    ) -> Result<()> {
        if config.db_path == ":memory:" {
            return result;
        }
        let reassert_res =
            reassert_connection_artifact_permissions(Path::new(&config.db_path), writes_occurred);
        match result {
            Ok(()) => {
                reassert_res?;
                Ok(())
            }
            Err(err) => {
                let _ = reassert_res;
                Err(err)
            }
        }
    }

    fn reassert_sqlite_artifact_permissions_after(&self, result: Result<()>) -> Result<()> {
        match result {
            Ok(()) => {
                self.reassert_sqlite_artifact_permissions()?;
                Ok(())
            }
            Err(err) => {
                let _ = self.reassert_sqlite_artifact_permissions();
                Err(err)
            }
        }
    }

    fn reassert_sqlite_artifact_permissions(&self) -> Result<()> {
        if self.read_only {
            return Ok(());
        }
        Self::reassert_sqlite_artifact_permissions_for_config(&self.config)
    }

    fn reassert_sqlite_artifact_permissions_for_config(config: &StorageConfig) -> Result<()> {
        if config.db_path == ":memory:" {
            return Ok(());
        }
        restrict_sqlite_artifact_permissions(Path::new(&config.db_path))
    }
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn available_disk_bytes(path: &str) -> Option<i64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    if path == ":memory:" {
        return None;
    }
    // Stat the parent dir so this works even before the file exists.
    let p = Path::new(path);
    let target = p
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let cpath = CString::new(target.as_os_str().as_bytes()).ok()?;
    // SAFETY: `cpath` is a valid NUL-terminated path; `stat` is zeroed
    // before being filled by statvfs(3).
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(cpath.as_ptr(), &mut stat) == 0 {
            let avail = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
            Some(avail.min(i64::MAX as u64) as i64)
        } else {
            None
        }
    }
}

#[cfg(not(unix))]
fn available_disk_bytes(_path: &str) -> Option<i64> {
    None
}

#[cfg(unix)]
fn ensure_filesystem_database_supported() -> Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn ensure_filesystem_database_supported() -> Result<()> {
    Err(crate::error::EngramError::Storage(
        "filesystem SQLite databases require atomic no-follow support; use ':memory:' on this platform"
            .to_string(),
    ))
}

impl StoragePool {
    /// Create a connection pool with the specified size
    pub fn new(config: StorageConfig, pool_size: usize) -> Result<Self> {
        let active_db = super::active_artifacts::register_active_database(&config.db_path);
        let pool_size = if config.db_path == ":memory:" {
            1
        } else {
            pool_size.max(1)
        };
        let mut pool = Vec::with_capacity(pool_size);

        for _ in 0..pool_size {
            let conn = Storage::create_connection(&config)?;
            let conn_arc = Arc::new(Mutex::new(conn));
            if let Some(ref reg) = active_db {
                reg.attach_connection(&conn_arc);
            }
            pool.push(conn_arc);
        }

        // Run migrations on first connection
        if let Some(first) = pool.first() {
            let conn = first.lock();
            run_migrations(&conn)?;
        }
        Storage::reassert_sqlite_artifact_permissions_for_config(&config)?;
        if let Some(ref reg) = active_db {
            reg.refresh_inodes();
        }

        Ok(Self {
            config,
            pool,
            next: std::sync::atomic::AtomicUsize::new(0),
            _active_db: active_db,
        })
    }

    /// Get a connection from the pool (round-robin).
    ///
    /// Because callers can retain the returned `Arc<Mutex<Connection>>` past
    /// pool destruction or extract raw ownership via `Arc::try_unwrap` +
    /// `Mutex::into_inner`, this conservatively marks the database as having an
    /// escaped handle for the process lifetime (Invariant #27).
    pub fn get(&self) -> Arc<Mutex<Connection>> {
        if let Some(ref reg) = self._active_db {
            reg.mark_escaped_handle();
        }
        let idx = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % self.pool.len();
        self.pool[idx].clone()
    }

    /// Execute a function with a connection from the pool
    pub fn with_connection<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let mut f = Some(f);
        let mut res = None;
        self.with_connection_dyn(&mut |conn| {
            let func = f.take().expect("closure runs exactly once");
            let output = func(conn)?;
            res = Some(output);
            Ok(())
        })?;
        Ok(res.expect("closure must run"))
    }

    fn with_connection_dyn(&self, f: &mut dyn FnMut(&Connection) -> Result<()>) -> Result<()> {
        crate::observability::record_storage_operation();
        let (result, writes_occurred) = {
            // Borrow internally without calling `self.get()` so scoped pool usage
            // does not mark an escaped connection handle.
            let idx =
                self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % self.pool.len();
            let conn = self.pool[idx].lock();
            let before = connection_total_changes(&conn);
            let res = f(&conn);
            let after = connection_total_changes(&conn);
            (res, before != after)
        };
        Storage::reassert_permissions_after_connection_for_config(
            &self.config,
            result,
            writes_occurred,
        )
    }

    /// Get configuration
    pub fn config(&self) -> &StorageConfig {
        &self.config
    }
}

impl Clone for Storage {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            conn: self.conn.clone(),
            read_only: self.read_only,
            _active_db: self._active_db.clone(),
        }
    }
}

/// Prepare the database path before SQLite opens it.
///
/// On Unix, missing Engram-owned parent directories are created as `0700`.
/// Existing parent directories are never recursively chmodded; if the direct
/// parent is permissive, Engram emits an actionable warning and leaves it
/// unchanged. On non-Unix platforms, Rust's standard library does not expose
/// POSIX mode bits, so this only creates missing directories and file-mode
/// hardening below is a no-op.
fn prepare_database_path(db_path: &Path) -> Result<()> {
    if let Some(parent) = db_path.parent().filter(|path| !path.as_os_str().is_empty()) {
        prepare_database_parent(parent)?;
    }
    Ok(())
}

#[cfg(unix)]
fn prepare_database_parent(parent: &Path) -> Result<()> {
    let parent_existed = parent.exists();
    if !parent_existed {
        create_dir_all_restrictive(parent)?;
    }
    if parent_existed {
        warn_if_parent_is_permissive(parent)?;
    }
    Ok(())
}

/// Make sure the database file exists as an owner-only regular file before
/// SQLite opens it. SQLite creates `-wal` and `-shm` with the database file's
/// mode, so a `0600` database yields `0600` side files.
///
/// An existing database may already be open by SQLite in this process (a
/// second `Storage::open`, `StoragePool`), so it is checked by path and never
/// opened here: closing a descriptor would drop SQLite's POSIX locks (G1).
/// A new file is created with `O_CREAT | O_EXCL`; that descriptor is closed
/// before any SQLite connection can know the new inode: `create_connection`
/// holds a process-wide lock across this and SQLite's open (residual: a
/// SQLite connection opened in this process by other code, outside
/// `Storage`, during that window).
#[cfg(unix)]
fn prepare_database_file(db_path: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let created = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(SQLITE_FILE_MODE)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(db_path);

    match created {
        Ok(file) => {
            drop(file);
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(db_path)?;
            if metadata.file_type().is_symlink() {
                return Err(EngramError::Storage(format!(
                    "refusing to open symlink SQLite database '{}'",
                    db_path.display()
                )));
            }
            if !metadata.is_file() {
                return Err(EngramError::Storage(format!(
                    "refusing to open non-regular SQLite database '{}'",
                    db_path.display()
                )));
            }
            let _ = restrict_sqlite_artifact_mode(db_path, || {})?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

#[cfg(unix)]
fn database_open_path(db_path: &Path) -> Result<PathBuf> {
    let parent = db_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = db_path.file_name().ok_or_else(|| {
        EngramError::Storage(format!(
            "SQLite database path '{}' has no file name",
            db_path.display()
        ))
    })?;
    Ok(parent.canonicalize()?.join(file_name))
}

#[cfg(not(unix))]
fn prepare_database_parent(parent: &Path) -> Result<()> {
    std::fs::create_dir_all(parent)?;
    Ok(())
}

#[cfg(unix)]
fn create_dir_all_restrictive(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    if dir.exists() {
        return Ok(());
    }

    if let Some(parent) = dir.parent().filter(|path| !path.as_os_str().is_empty()) {
        create_dir_all_restrictive(parent)?;
    }

    match std::fs::DirBuilder::new()
        .mode(ENGRAM_OWNED_DIR_MODE)
        .create(dir)
    {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[cfg(unix)]
fn warn_if_parent_is_permissive(parent: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = std::fs::metadata(parent)?.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        tracing::warn!(
            path = %crate::observability::redact::path_label(parent),
            mode = %format_args!("{mode:03o}"),
            "Database parent directory is accessible by group or others; Engram will not chmod \
             pre-existing directories recursively. Move the database under an Engram-owned \
             private directory or run `chmod 700` on the parent directory."
        );
    }
    Ok(())
}

/// Reassert permissions after a connection call.
///
/// On pure read-only queries where the primary database file mode is already `0600`
/// and `total_changes` has not changed on this handle, redundant `lstat` checks on
/// sidecar `-wal` and `-shm` artifacts are skipped. If writes occurred or the main
/// database file mode was broadened, sidecars are rechecked and narrowed as well.
#[cfg(unix)]
fn reassert_connection_artifact_permissions(db_path: &Path, writes_occurred: bool) -> Result<()> {
    let db_mode_narrowed = restrict_sqlite_artifact_mode(db_path, || {})?;
    if db_mode_narrowed || writes_occurred {
        restrict_sqlite_sidecar_permissions(db_path)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn reassert_connection_artifact_permissions(_db_path: &Path, _writes_occurred: bool) -> Result<()> {
    Ok(())
}

/// Narrow sidecars (`-wal` and `-shm`) to at most `0600`, by path only.
#[cfg(unix)]
fn restrict_sqlite_sidecar_permissions(db_path: &Path) -> Result<()> {
    for path in sqlite_sidecar_paths(db_path) {
        let _ = restrict_sqlite_artifact_mode(&path, || {})?;
    }
    Ok(())
}

/// Narrow the database, `-wal` and `-shm` to at most `0600`, by path only.
///
/// This runs after every storage call, while SQLite holds POSIX (fcntl)
/// advisory locks on these files. Those locks belong to the (process, inode)
/// pair: closing ANY descriptor of the file drops every lock the process
/// holds on it, behind the back of SQLite's unix VFS. Another process that
/// then opens and closes the database deletes the live WAL, and later commits
/// are lost (G1). So this function never opens the artifacts; it uses
/// `lstat` + `fchmodat`, which take no descriptor.
#[cfg(unix)]
fn restrict_sqlite_artifact_permissions(db_path: &Path) -> Result<()> {
    for path in sqlite_artifact_paths(db_path) {
        let _ = restrict_sqlite_artifact_mode(&path, || {})?;
    }
    Ok(())
}

/// Narrow one artifact's mode to `mode & 0600` without opening it.
///
/// Returns `Ok(true)` if the mode was narrowed from a broader mode,
/// or `Ok(false)` if the mode was already restricted or untouched.
///
/// Missing files and non-regular files are left alone; symlinks are refused.
/// The mode is only ever narrowed relative to what `lstat` saw.
///
/// TOCTOU residual: the `lstat` and the chmod are separate path lookups. The
/// chmod itself never follows a symlink where `AT_SYMLINK_NOFOLLOW` works
/// (macOS; Linux with glibc >= 2.32 or musl, via `fchmodat2` or an `O_PATH`
/// descriptor, and the kernel does not release POSIX locks when an `O_PATH`
/// descriptor closes). Where the flag is unsupported (older glibc, seccomp),
/// the fallback re-checks that the path is still the same regular file
/// (device + inode) and then calls `chmod`, which could follow a symlink
/// swapped in between those two calls. In every case, a process that can
/// rename entries in the database directory can make the chmod hit another
/// file owned by this user and set it to the mode computed for the artifact
/// (owner-only, but possibly adding owner bits that file lacked). That
/// process can already replace the database itself, so Engram-owned database
/// directories are created `0700`.
///
/// `before_chmod` runs between the check and the chmod (a test seam for the
/// race above; production passes a no-op).
#[cfg(unix)]
fn restrict_sqlite_artifact_mode(path: &Path, before_chmod: impl FnOnce()) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    if metadata.file_type().is_symlink() {
        return Err(refuse_symlink_artifact(path));
    }
    if !metadata.is_file() {
        return Ok(false);
    }

    let current = metadata.permissions().mode() & 0o777;
    let restricted = current & SQLITE_FILE_MODE;
    if restricted == current {
        return Ok(false);
    }
    before_chmod();
    chmod_artifact_no_follow(path, restricted, &metadata)?;
    Ok(true)
}

#[cfg(unix)]
fn chmod_artifact_no_follow(path: &Path, mode: u32, seen: &std::fs::Metadata) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        EngramError::Storage(format!(
            "SQLite artifact path '{}' contains a NUL byte",
            path.display()
        ))
    })?;
    // `mode` is at most 0o777, so it fits `mode_t` on every Unix (u16 on macOS).
    #[allow(clippy::unnecessary_cast)]
    let c_mode = mode as libc::mode_t;
    // SAFETY: `c_path` is a valid NUL-terminated path for the whole call;
    // fchmodat does not retain the pointer.
    let rc = unsafe {
        libc::fchmodat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            c_mode,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        warn_if_replaced_by_symlink(path);
        return Ok(());
    }

    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        // The artifact vanished (for example a WAL deleted by a checkpoint).
        Some(libc::ENOENT) => Ok(()),
        // Old glibc without no-follow chmod (ENOTSUP), a seccomp filter that
        // rejects `fchmodat2` with ENOSYS/EPERM instead of letting glibc fall
        // back, or (newer Linux) the path became a symlink after the lstat
        // above (EOPNOTSUPP). Re-check, then chmod by path; a genuine EPERM
        // (not the owner) fails again there and is reported.
        // (A slice, not a pattern: ENOTSUP == EOPNOTSUPP on Linux.)
        Some(code)
            if [libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS, libc::EPERM].contains(&code) =>
        {
            chmod_artifact_after_recheck(path, mode, seen)
        }
        _ => Err(err.into()),
    }
}

/// macOS applies `AT_SYMLINK_NOFOLLOW` to a symlink swapped in after the
/// lstat by changing the link's own mode; the target is untouched, but the
/// artifact was not narrowed, so say so.
#[cfg(unix)]
fn warn_if_replaced_by_symlink(path: &Path) {
    if let Ok(now) = std::fs::symlink_metadata(path) {
        if now.file_type().is_symlink() {
            tracing::warn!(
                path = %crate::observability::redact::path_label(path),
                "SQLite artifact was replaced by a symlink while its permissions were being \
                 restricted; the link was not followed"
            );
        }
    }
}

/// Fallback when no-follow chmod is unavailable: chmod by path only if the
/// path is still the regular file `seen` (same device and inode).
#[cfg(unix)]
fn chmod_artifact_after_recheck(path: &Path, mode: u32, seen: &std::fs::Metadata) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let now = match std::fs::symlink_metadata(path) {
        Ok(now) => now,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    if now.file_type().is_symlink() {
        return Err(refuse_symlink_artifact(path));
    }
    if !now.is_file() || now.dev() != seen.dev() || now.ino() != seen.ino() {
        return Err(EngramError::Storage(format!(
            "SQLite artifact '{}' changed while restricting its permissions",
            path.display()
        )));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(unix)]
fn refuse_symlink_artifact(path: &Path) -> EngramError {
    EngramError::Storage(format!(
        "refusing to chmod symlink SQLite artifact '{}'",
        path.display()
    ))
}

#[cfg(not(unix))]
fn restrict_sqlite_artifact_permissions(_db_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sqlite_sidecar_paths(db_path: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(2);
    for suffix in ["-wal", "-shm"] {
        let mut path = db_path.as_os_str().to_os_string();
        path.push(suffix);
        paths.push(PathBuf::from(path));
    }
    paths
}

#[cfg(unix)]
fn sqlite_artifact_paths(db_path: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(3);
    paths.push(db_path.to_path_buf());
    paths.extend(sqlite_sidecar_paths(db_path));
    paths
}

#[cfg(test)]
#[path = "connection_tests.rs"]
mod tests;
