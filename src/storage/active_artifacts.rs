//! Guards for the database files that this process has open through SQLite (G1).
//!
//! POSIX (fcntl) locks belong to the (process, inode) pair: closing ANY
//! descriptor of the active database or its `-shm` drops every lock this
//! process holds on it, behind the back of SQLite's unix VFS. Another process
//! that then opens and closes the database deletes the live WAL and later
//! commits are lost. Code that opens caller-controlled paths must therefore
//! refuse the active SQLite files, and code that needs the database bytes
//! must go through SQLite (`VACUUM INTO`), never a raw `File`.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};

use parking_lot::{Condvar, Mutex};
use rusqlite::Connection;

use super::connection::Storage;
use crate::error::{EngramError, Result};

#[derive(Debug, Clone)]
struct PathIdentity {
    canonical: PathBuf,
    follow_canonical: Option<PathBuf>,
    #[cfg(unix)]
    inode: Option<(u64, u64)>,
}

#[derive(Debug, Clone)]
struct DbIdentity {
    canonical_db: PathBuf,
    artifact_paths: Vec<PathBuf>,
    #[cfg(unix)]
    artifact_inodes: Vec<(u64, u64)>,
}

/// Pre-resolve a caller path OUTSIDE `ARTIFACT_COORD` so lock-held matching
/// never invokes blocking filesystem syscalls (`stat`/`canonicalize`).
fn resolve_path_identity(path: &Path) -> PathIdentity {
    let canonical = resolved_name(path).unwrap_or_else(|| path.to_path_buf());
    let follow_canonical = std::fs::canonicalize(path).ok();
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    };
    PathIdentity {
        canonical,
        follow_canonical,
        #[cfg(unix)]
        inode,
    }
}

/// Pre-resolve a database path and all its SQLite sidecar paths/inodes OUTSIDE
/// `ARTIFACT_COORD` so lock-held matching is strictly pure in-memory.
fn resolve_db_identity(db_path: &Path) -> DbIdentity {
    let canonical_db = resolved_name(db_path).unwrap_or_else(|| db_path.to_path_buf());
    let raw_artifacts = artifact_paths(&canonical_db, &SIDE_SUFFIXES);
    let mut artifact_paths_vec = Vec::with_capacity(raw_artifacts.len());
    #[cfg(unix)]
    let mut artifact_inodes = Vec::new();
    for artifact in raw_artifacts {
        let resolved = resolved_name(&artifact).unwrap_or_else(|| artifact.clone());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(meta) = std::fs::metadata(&artifact) {
                let id = (meta.dev(), meta.ino());
                if !artifact_inodes.contains(&id) {
                    artifact_inodes.push(id);
                }
            }
        }
        artifact_paths_vec.push(resolved);
    }
    DbIdentity {
        canonical_db,
        artifact_paths: artifact_paths_vec,
        #[cfg(unix)]
        artifact_inodes,
    }
}

/// Pure in-memory match between a pre-resolved database identity and a
/// pre-resolved candidate path identity (zero filesystem I/O).
fn db_matches_path_in_memory(db: &DbIdentity, target: &PathIdentity) -> bool {
    if db.artifact_paths.iter().any(|p| p == &target.canonical) {
        return true;
    }
    if let Some(ref followed) = target.follow_canonical {
        if db.artifact_paths.iter().any(|p| p == followed) {
            return true;
        }
    }
    #[cfg(unix)]
    if let Some(target_ino) = target.inode {
        if db.artifact_inodes.contains(&target_ino) {
            return true;
        }
    }
    false
}

struct ActiveDbEntry {
    identity: DbIdentity,
    /// Connections currently opening or owned by a live `Storage`/`StoragePool`
    /// wrapper (decremented only AFTER the connection's `Drop` finishes closing SQLite).
    pinned_count: usize,
    /// Weak handles to every `Arc<Mutex<Connection>>` created for this database.
    live_conns: Vec<Weak<Mutex<Connection>>>,
    /// Set conservatively when an unrestricted handle escapes scoped wrapper
    /// ownership — either via `StoragePool::get()` (`Arc<Mutex<Connection>>`
    /// extractable with `Arc::try_unwrap` + `Mutex::into_inner`) or via
    /// `Storage::connection()` (`MutexGuard<'_, Connection>` implementing
    /// `DerefMut`, allowing `std::mem::replace` extraction).
    escaped_handle: bool,
}

impl ActiveDbEntry {
    fn prune_and_is_active(&mut self) -> bool {
        self.live_conns.retain(|w| w.strong_count() > 0);
        self.pinned_count > 0 || self.escaped_handle || !self.live_conns.is_empty()
    }
}

struct ArtifactCoordinator {
    active_dbs: HashMap<PathBuf, ActiveDbEntry>,
    active_raw_opens: HashMap<PathBuf, (PathIdentity, usize)>,
    #[cfg(test)]
    waiting_db_openers: usize,
}

impl ArtifactCoordinator {
    fn new() -> Self {
        Self {
            active_dbs: HashMap::new(),
            active_raw_opens: HashMap::new(),
            #[cfg(test)]
            waiting_db_openers: 0,
        }
    }

    fn prune_active_dbs(&mut self) {
        self.active_dbs
            .retain(|_, entry| entry.prune_and_is_active());
    }

    fn has_active_db_matching(&mut self, candidate: &PathIdentity) -> bool {
        self.prune_active_dbs();
        self.active_dbs
            .values()
            .any(|entry| db_matches_path_in_memory(&entry.identity, candidate))
    }

    fn has_raw_open_matching(&self, db: &DbIdentity) -> bool {
        self.active_raw_opens
            .values()
            .any(|(raw_id, count)| *count > 0 && db_matches_path_in_memory(db, raw_id))
    }
}

/// Process-wide coordinator serializing raw filesystem descriptor lifetimes
/// against SQLite connection open/close lifetimes (Invariant #27).
///
/// Lock order: `ARTIFACT_COORD` is strictly a leaf lock performing ONLY pure
/// in-memory state updates and comparisons (zero filesystem syscalls, never
/// acquired while holding `DATABASE_OPEN_LOCK`, and never held across SQLite
/// opens or blocking file I/O).
static ARTIFACT_COORD: LazyLock<(Mutex<ArtifactCoordinator>, Condvar)> =
    LazyLock::new(|| (Mutex::new(ArtifactCoordinator::new()), Condvar::new()));

/// RAII registration guard held by [`Storage`], [`super::connection::StoragePool`],
/// and in-flight database open scopes.
///
/// Must be declared AFTER the SQLite `Connection` field(s) so Rust's drop order
/// finishes closing SQLite before decrementing `pinned_count`.
#[derive(Debug)]
pub(crate) struct ActiveDbRegistration {
    db_path: PathBuf,
}

impl ActiveDbRegistration {
    /// Attach a weak reference to a live `Arc<Mutex<Connection>>`.
    pub(crate) fn attach_connection(&self, conn: &Arc<Mutex<Connection>>) {
        let mut coord = ARTIFACT_COORD.0.lock();
        if let Some(entry) = coord.active_dbs.get_mut(&self.db_path) {
            entry.live_conns.push(Arc::downgrade(conn));
        }
    }

    /// Conservatively retain protection for the process lifetime once a caller
    /// accesses an unrestricted handle (`StoragePool::get()` or
    /// `Storage::connection()`) whose underlying `rusqlite::Connection` could
    /// be extracted and outlive the owning wrapper (Invariant #27).
    pub(crate) fn mark_escaped_handle(&self) {
        let mut coord = ARTIFACT_COORD.0.lock();
        if let Some(entry) = coord.active_dbs.get_mut(&self.db_path) {
            entry.escaped_handle = true;
        }
    }

    /// Refresh cached `(dev, ino)` artifact identities OUTSIDE `ARTIFACT_COORD`
    /// after SQLite finishes creating the database and `-wal`/`-shm` sidecars.
    pub(crate) fn refresh_inodes(&self) {
        let fresh = resolve_db_identity(&self.db_path);
        let mut coord = ARTIFACT_COORD.0.lock();
        if let Some(entry) = coord.active_dbs.get_mut(&self.db_path) {
            entry.identity = fresh;
        }
    }
}

impl Drop for ActiveDbRegistration {
    fn drop(&mut self) {
        let mut coord = ARTIFACT_COORD.0.lock();
        if let Some(entry) = coord.active_dbs.get_mut(&self.db_path) {
            entry.pinned_count = entry.pinned_count.saturating_sub(1);
            if !entry.prune_and_is_active() {
                coord.active_dbs.remove(&self.db_path);
            }
        }
    }
}

/// Begin opening an on-disk SQLite database: pre-resolves paths/inodes outside
/// `ARTIFACT_COORD`, waits until any in-flight raw filesystem descriptor
/// targeting this database or its sidecars has closed, then atomically registers
/// `db_path` in `ARTIFACT_COORD` BEFORE SQLite opens the file.
pub(crate) fn register_active_database(db_path: &str) -> Option<ActiveDbRegistration> {
    if db_path == ":memory:" {
        return None;
    }
    // Pre-resolve canonical paths and existing inodes OUTSIDE `ARTIFACT_COORD`.
    let db_identity = resolve_db_identity(Path::new(db_path));
    let canonical = db_identity.canonical_db.clone();
    let (lock, cvar) = &*ARTIFACT_COORD;
    let mut coord = lock.lock();
    while coord.has_raw_open_matching(&db_identity) {
        #[cfg(test)]
        {
            coord.waiting_db_openers += 1;
        }
        cvar.wait(&mut coord);
        #[cfg(test)]
        {
            coord.waiting_db_openers -= 1;
        }
    }
    let entry = coord
        .active_dbs
        .entry(canonical.clone())
        .or_insert_with(|| ActiveDbEntry {
            identity: db_identity.clone(),
            pinned_count: 0,
            live_conns: Vec::new(),
            escaped_handle: false,
        });
    entry.identity = db_identity;
    entry.pinned_count += 1;
    Some(ActiveDbRegistration { db_path: canonical })
}

/// RAII guard for a raw filesystem open (snapshot, document ingest, attestation)
/// coordinated against concurrent `Storage::open` / `StoragePool::new`.
///
/// Always drop the raw `std::fs::File` BEFORE dropping this guard so waiting
/// SQLite openers never open the database until the raw descriptor is closed.
#[derive(Debug)]
pub(crate) struct RawPathGuard {
    canonical_path: PathBuf,
}

impl Drop for RawPathGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*ARTIFACT_COORD;
        let mut coord = lock.lock();
        if let Some((_, count)) = coord.active_raw_opens.get_mut(&self.canonical_path) {
            if *count <= 1 {
                coord.active_raw_opens.remove(&self.canonical_path);
            } else {
                *count -= 1;
            }
        }
        cvar.notify_all();
    }
}

/// Atomically verify `path` is not an active/opening SQLite artifact and register
/// an in-flight raw open guard so no concurrent `Storage::open` can open `path`
/// in SQLite until this guard is dropped after closing the raw descriptor.
///
/// All filesystem resolution runs OUTSIDE `ARTIFACT_COORD`.
pub(crate) fn acquire_raw_path_guard(path: &Path) -> Result<RawPathGuard> {
    refuse_descriptor_alias(path)?;
    let path_id = resolve_path_identity(path);
    let canonical = path_id.canonical.clone();
    let mut coord = ARTIFACT_COORD.0.lock();
    if coord.has_active_db_matching(&path_id) {
        return Err(refuse_active(path));
    }
    let entry = coord
        .active_raw_opens
        .entry(canonical.clone())
        .or_insert_with(|| (path_id.clone(), 0));
    entry.0 = path_id;
    entry.1 += 1;
    Ok(RawPathGuard {
        canonical_path: canonical,
    })
}

/// A raw regular-file descriptor whose lifetime is coupled to a [`RawPathGuard`].
///
/// Field declaration order guarantees `file` closes its OS descriptor FIRST,
/// and `_raw_guard` releases the coordination slot and notifies waiting
/// `Storage::open` callers SECOND (preventing Invariant #27 close races).
#[derive(Debug)]
pub(crate) struct GuardedFile {
    file: std::fs::File,
    _raw_guard: RawPathGuard,
}

impl GuardedFile {
    pub(crate) fn new(file: std::fs::File, raw_guard: RawPathGuard) -> Self {
        Self {
            file,
            _raw_guard: raw_guard,
        }
    }

    pub(crate) fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.file.metadata()
    }
}

impl Read for GuardedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Seek for GuardedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Refuse `path` if it matches ANY active or opening SQLite database (or its
/// `-wal`, `-shm`, `-journal` sidecars) currently open in this process.
#[cfg(any(feature = "snapshot", test))]
pub(crate) fn refuse_any_active_sqlite_artifact(path: &Path) -> Result<()> {
    refuse_descriptor_alias(path)?;
    let path_id = resolve_path_identity(path);
    let mut coord = ARTIFACT_COORD.0.lock();
    if coord.has_active_db_matching(&path_id) {
        return Err(refuse_active(path));
    }
    Ok(())
}

/// Collect `(dev, ino)` pairs for `storage` (when provided) PLUS every on-disk
/// SQLite database currently open anywhere in this process (and its sidecars).
#[cfg(unix)]
pub(crate) fn collect_active_protected_inodes(storage: Option<&Storage>) -> Vec<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    let mut db_paths: Vec<PathBuf> = {
        let mut coord = ARTIFACT_COORD.0.lock();
        coord.prune_active_dbs();
        coord.active_dbs.keys().cloned().collect()
    };
    if let Some(s) = storage {
        if s.db_path() != ":memory:" {
            let p = PathBuf::from(s.db_path());
            if !db_paths.contains(&p) {
                db_paths.push(p);
            }
        }
    }
    let mut inodes = Vec::new();
    for db in &db_paths {
        for artifact in artifact_paths(db, &SIDE_SUFFIXES) {
            if let Ok(meta) = std::fs::metadata(&artifact) {
                let id = (meta.dev(), meta.ino());
                if !inodes.contains(&id) {
                    inodes.push(id);
                }
            }
        }
    }
    inodes
}

/// SQLite side files that live next to the database.
const SIDE_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// File name of the copy inside an [`ActiveDbSnapshot`] directory.
const SNAPSHOT_FILE_NAME: &str = "engram-snapshot.db";

impl Storage {
    /// Refuse `path` if it is the active database or one of its SQLite side
    /// files (`-wal`, `-shm`, `-journal`).
    ///
    /// Compares device + inode for existing files (so symlinks and hard links
    /// to the database are caught) and the resolved name for paths that do
    /// not exist yet (a side file SQLite may create later). Call it right
    /// before opening a caller-supplied path.
    ///
    /// Residual: this is a check, then the caller opens by path; a process
    /// that can rename entries in between can still redirect the open.
    pub fn refuse_active_sqlite_artifact(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        refuse_descriptor_alias(path)?;
        if self.is_active_sqlite_artifact(path) {
            return Err(refuse_active(path));
        }
        Ok(())
    }

    /// Like [`Self::refuse_active_sqlite_artifact`], but allows the active
    /// `-wal` (and `-journal`): SQLite takes no POSIX locks on those, so
    /// reading them (WAL replication status / delta extraction) cannot drop
    /// its locks. Refuses the database file and `-shm`, which carry locks.
    pub fn refuse_lock_bearing_sqlite_file(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        refuse_descriptor_alias(path)?;
        if self.db_path() != ":memory:"
            && matches_any(path, &artifact_paths(Path::new(self.db_path()), &["-shm"]))
        {
            return Err(refuse_active(path));
        }
        Ok(())
    }

    /// True when `path` is the active database or one of its side files.
    pub fn is_active_sqlite_artifact(&self, path: impl AsRef<Path>) -> bool {
        if self.db_path() == ":memory:" {
            return false;
        }
        is_active_sqlite_artifact_for_db(Path::new(self.db_path()), path.as_ref())
    }

    /// Write a consistent copy of the database (including committed WAL
    /// content) to `destination` through SQLite's `VACUUM INTO`.
    ///
    /// `destination` must not exist or must be an empty file. SQLite opens
    /// and closes only `destination`; the active files are never opened
    /// outside SQLite.
    pub fn vacuum_into(&self, destination: impl AsRef<Path>) -> Result<()> {
        let destination = destination.as_ref();
        self.refuse_active_sqlite_artifact(destination)?;
        // The connection was opened with SQLITE_OPEN_NOFOLLOW, which SQLite
        // also applies to VACUUM INTO and which rejects a symlink in ANY
        // path component (macOS: /var -> /private/var), so resolve the parent.
        let destination = resolved_name(destination).ok_or_else(|| {
            EngramError::InvalidInput(format!(
                "snapshot path '{}' has no resolvable parent directory",
                destination.display()
            ))
        })?;
        let target = destination.to_str().ok_or_else(|| {
            EngramError::InvalidInput(format!(
                "snapshot path '{}' is not valid UTF-8",
                destination.display()
            ))
        })?;
        self.with_connection(|conn| {
            conn.execute("VACUUM INTO ?1", [target])?;
            Ok(())
        })
    }

    /// Consistent, owner-only copy of the database in a private temporary
    /// directory, removed on drop. For read-only consumers that must open
    /// the database themselves (for example DuckDB's SQLite scanner, which
    /// links its own SQLite copy and would otherwise drop this process's
    /// locks on the active file).
    pub fn snapshot_copy(&self) -> Result<ActiveDbSnapshot> {
        if self.db_path() == ":memory:" {
            return Err(EngramError::InvalidInput(
                "in-memory databases have no file to snapshot".to_string(),
            ));
        }
        let dir = create_private_temp_dir()?;
        let snapshot = ActiveDbSnapshot {
            path: dir.join(SNAPSHOT_FILE_NAME),
            dir,
        };
        self.vacuum_into(&snapshot.path)?;
        Ok(snapshot)
    }
}

/// A private on-disk copy of the database; the directory is removed on drop.
#[derive(Debug)]
pub struct ActiveDbSnapshot {
    dir: PathBuf,
    path: PathBuf,
}

impl ActiveDbSnapshot {
    /// Path of the snapshot database file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ActiveDbSnapshot {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.dir) {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    dir = %crate::observability::redact::path_label(&self.dir),
                    error_class = %crate::observability::redact::io_class(&err),
                    "failed to remove database snapshot directory"
                );
            }
        }
    }
}

fn refuse_active(path: &Path) -> EngramError {
    EngramError::InvalidInput(format!(
        "refusing to use '{}': it is the active Engram database or one of its \
         SQLite side files; use a closed copy or a snapshot instead",
        path.display()
    ))
}

/// Paths under `/dev` and `/proc` can name an already-open descriptor of the
/// database (`/dev/fd/N`, `/proc/self/fd/N`). On macOS, `stat` of
/// `/dev/fd/N` reports the devfs device, so a device + inode comparison
/// misses it, and opening and closing it drops this process's POSIX locks.
/// Such paths are never legitimate inputs here, so they are refused outright.
fn refuse_descriptor_alias(path: &Path) -> Result<()> {
    if is_descriptor_alias_path(path) {
        return Err(EngramError::InvalidInput(format!(
            "refusing to use '{}': paths under /dev and /proc can alias open file \
             descriptors of the active Engram database",
            path.display()
        )));
    }
    Ok(())
}

pub(crate) fn is_descriptor_alias_path(path: &Path) -> bool {
    let special = |p: &Path| p.starts_with("/dev") || p.starts_with("/proc");
    special(path)
        || std::path::absolute(path).is_ok_and(|p| special(&p))
        || resolved_name(path).is_some_and(|p| special(&p))
        || std::fs::canonicalize(path).is_ok_and(|p| special(&p))
}

#[cfg(any(feature = "cloud", test))]
pub(crate) fn is_same_sqlite_file(active_db: &Path, candidate: &Path) -> bool {
    matches_any(candidate, &[active_db.to_path_buf()])
}

pub(crate) fn is_active_sqlite_artifact_for_db(active_db: &Path, candidate: &Path) -> bool {
    matches_any(candidate, &artifact_paths(active_db, &SIDE_SUFFIXES))
}

fn artifact_paths(db_path: &Path, suffixes: &[&str]) -> Vec<PathBuf> {
    let mut paths = vec![db_path.to_path_buf()];
    for suffix in suffixes {
        let mut path = db_path.as_os_str().to_os_string();
        path.push(suffix);
        paths.push(PathBuf::from(path));
    }
    paths
}

fn matches_any(path: &Path, artifacts: &[PathBuf]) -> bool {
    let candidate_name = resolved_name(path);
    artifacts.iter().any(|artifact| {
        same_inode(path, artifact)
            || (candidate_name.is_some() && candidate_name == resolved_name(artifact))
    })
}

#[cfg(unix)]
fn same_inode(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => {
            a.ino() == b.ino() && (a.dev() == b.dev() || is_descriptor_fs_device(a.dev()))
        }
        _ => false,
    }
}

/// Devices of the descriptor filesystems (macOS devfs/fdesc, Linux procfs),
/// whose `stat` keeps the target's inode but not its device.
#[cfg(unix)]
fn is_descriptor_fs_device(dev: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    ["/dev", "/dev/fd", "/proc/self/fd"]
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .any(|m| m.dev() == dev)
}

#[cfg(not(unix))]
fn same_inode(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Canonical parent directory joined with the file name, or `None` when the
/// parent cannot be resolved.
fn resolved_name(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Some(std::fs::canonicalize(parent).ok()?.join(name))
}

fn create_private_temp_dir() -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "engram-db-snapshot-{}-{}-{}",
        std::process::id(),
        nanos,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{StorageConfig, StorageMode};

    fn open(path: &Path) -> Storage {
        Storage::open(StorageConfig {
            db_path: path.to_string_lossy().into_owned(),
            storage_mode: StorageMode::Local,
            cloud_uri: None,
            encrypt_cloud: false,
            confidence_half_life_days: 30.0,
            auto_sync: false,
            sync_debounce_ms: 5000,
        })
        .expect("open storage")
    }

    #[test]
    fn active_files_and_aliases_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.db");
        let storage = open(&db);
        storage
            .with_connection(
                |c| Ok(c.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(1);")?),
            )
            .unwrap();

        assert!(storage.refuse_active_sqlite_artifact(&db).is_err());
        assert!(storage
            .refuse_active_sqlite_artifact(dir.path().join("memory.db-wal"))
            .is_err());
        // Not created yet, but SQLite would use it.
        assert!(storage
            .refuse_active_sqlite_artifact(dir.path().join("memory.db-journal"))
            .is_err());
        assert!(storage
            .refuse_active_sqlite_artifact(dir.path().join(".").join("memory.db"))
            .is_err());

        #[cfg(unix)]
        {
            let link = dir.path().join("photo.png");
            std::os::unix::fs::symlink(&db, &link).unwrap();
            let err = storage.refuse_active_sqlite_artifact(&link).unwrap_err();
            assert!(err.to_string().contains("active Engram database"), "{err}");
            let hard = dir.path().join("hard.db");
            std::fs::hard_link(&db, &hard).unwrap();
            assert!(storage.refuse_active_sqlite_artifact(&hard).is_err());
        }

        let other = dir.path().join("other.db");
        std::fs::write(&other, b"x").unwrap();
        storage.refuse_active_sqlite_artifact(&other).unwrap();
        storage
            .refuse_active_sqlite_artifact(dir.path().join("missing.md"))
            .unwrap();
    }

    /// macOS `/dev/fd/N` stat reports the devfs device; Linux `/proc/self/fd/N`
    /// is a magic link. Both name an open descriptor of the database.
    #[cfg(unix)]
    #[test]
    fn descriptor_aliases_of_the_active_database_are_refused() {
        use std::os::unix::io::AsRawFd;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.db");
        let storage = open(&db);
        // Only to obtain a descriptor number; this test does not rely on locks.
        let file = std::fs::File::open(&db).unwrap();
        let fd = file.as_raw_fd();

        let aliases: Vec<PathBuf> = [
            Some(format!("/dev/fd/{fd}")),
            cfg!(target_os = "linux").then(|| format!("/proc/self/fd/{fd}")),
        ]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .collect();
        for alias in &aliases {
            let err = storage.refuse_active_sqlite_artifact(alias).unwrap_err();
            assert!(
                err.to_string().contains("/dev and /proc"),
                "{alias:?}: {err}"
            );
            assert!(storage.refuse_lock_bearing_sqlite_file(alias).is_err());
        }
        // A symlink to the descriptor path resolves to it and is refused too.
        let link = dir.path().join("notes.md");
        std::os::unix::fs::symlink(&aliases[0], &link).unwrap();
        assert!(storage.refuse_active_sqlite_artifact(&link).is_err());
        drop(file);
    }

    #[test]
    fn lock_bearing_guard_allows_the_wal_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.db");
        let storage = open(&db);
        storage
            .with_connection(
                |c| Ok(c.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(1);")?),
            )
            .unwrap();
        storage
            .refuse_lock_bearing_sqlite_file(dir.path().join("memory.db-wal"))
            .unwrap();
        assert!(storage.refuse_lock_bearing_sqlite_file(&db).is_err());
        assert!(storage
            .refuse_lock_bearing_sqlite_file(dir.path().join("memory.db-shm"))
            .is_err());
    }

    #[test]
    fn in_memory_storage_refuses_nothing() {
        let storage = Storage::open_in_memory().unwrap();
        storage.refuse_active_sqlite_artifact(":memory:").unwrap();
        assert!(storage.snapshot_copy().is_err());
    }

    #[test]
    fn snapshot_copy_holds_committed_rows_and_is_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let storage = open(&dir.path().join("memory.db"));
        storage
            .with_connection(
                |c| Ok(c.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(7);")?),
            )
            .unwrap();

        let snapshot = storage.snapshot_copy().unwrap();
        let conn = rusqlite::Connection::open(snapshot.path()).unwrap();
        let x: i64 = conn.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(x, 7);
        drop(conn);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let parent = snapshot.path().parent().unwrap().to_path_buf();
            let mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let parent = snapshot.path().parent().unwrap().to_path_buf();
        drop(snapshot);
        assert!(!parent.exists());
    }

    #[test]
    fn vacuum_into_refuses_the_active_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.db");
        let storage = open(&db);
        assert!(storage.vacuum_into(&db).is_err());
    }

    #[test]
    fn same_sqlite_file_matches_main_db_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.db");
        let _storage = open(&db);
        assert!(is_same_sqlite_file(&db, &db));
        assert!(!is_same_sqlite_file(&db, &dir.path().join("memory.db-wal")));
        assert!(!is_same_sqlite_file(&db, &dir.path().join("other.db")));
    }

    #[test]
    fn concurrent_storage_open_waits_for_raw_descriptor_guard_to_close() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{mpsc, Arc, Barrier};
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("coord.db");
        // Seed and close the database so it exists on disk with zero live connections.
        {
            let initial = open(&db);
            initial
                .with_connection(|c| {
                    Ok(c.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(1);")?)
                })
                .unwrap();
        }

        // Acquire a raw descriptor guard simulating an active raw snapshot/document open.
        let raw_guard = acquire_raw_path_guard(&db).expect("acquire raw guard on closed db");
        let raw_file = std::fs::File::open(&db).expect("open raw file");
        let guarded = GuardedFile::new(raw_file, raw_guard);

        let started = Arc::new(Barrier::new(2));
        let opened = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel();
        let started_t = Arc::clone(&started);
        let opened_t = Arc::clone(&opened);
        let db_t = db.clone();

        let opener = std::thread::spawn(move || {
            started_t.wait();
            let s = open(&db_t);
            opened_t.store(true, Ordering::SeqCst);
            let _ = done_tx.send(());
            s
        });

        started.wait();
        // Deterministically wait until the opener thread enters `cvar.wait` inside
        // `register_active_database` (no fixed-duration sleep assumption).
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        let mut observed_waiter = false;
        while Instant::now() < wait_deadline {
            if ARTIFACT_COORD.0.lock().waiting_db_openers >= 1 {
                observed_waiter = true;
                break;
            }
            std::thread::yield_now();
        }
        // Check `!opened` BEFORE dropping `guarded`, then ALWAYS drop `guarded`
        // before asserting so a failure never leaves the opener thread wedged.
        let opened_while_guarded = opened.load(Ordering::SeqCst);
        drop(guarded);

        assert!(
            observed_waiter,
            "opener thread must deterministically register on ARTIFACT_COORD condvar"
        );
        assert!(
            !opened_while_guarded,
            "Storage::open must block while a raw descriptor guard holds the target file"
        );

        // Bounded completion check BEFORE `join()` so a hang fails promptly.
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Storage::open must complete promptly after raw descriptor closes");
        let storage = opener.join().expect("opener thread");

        // Once SQLite is live, any new raw guard on the database must fail closed.
        let err =
            acquire_raw_path_guard(&db).expect_err("raw guard must refuse live SQLite database");
        assert!(
            err.to_string().contains("active Engram database"),
            "unexpected refusal: {err}"
        );
        drop(storage);
    }
}
