//! Interrupt, restart, retry and concurrent-writer behaviour of cloud sync (C6).
//!
//! Offline: an in-memory object store stands in for S3/R2. Delivery contract:
//! uploads replace the whole object (a repeated upload is idempotent), a
//! download either replaces the local file completely or leaves it untouched,
//! and the background worker retries a failed push a bounded number of times.
use super::*;
use crate::storage::migrations::run_migrations;
use crate::sync::worker::{
    DirtyTracker, RetryDecision, SyncWorker, MAX_BACKOFF, MAX_PUSH_ATTEMPTS,
};
use crate::sync::{get_sync_status, SyncDirection};
use parking_lot::Mutex as PlMutex;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

fn write(path: &std::path::Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("test file is written");
}

#[test]
fn cancelled_download_with_queued_file_creation_leaves_no_temp_file() {
    assert_cancelled_download_cleanup(CancelPoint::QueuedPreparation);
}

#[test]
fn cancelled_download_with_undelivered_preparation_leaves_no_temp_file() {
    assert_cancelled_download_cleanup(CancelPoint::UndeliveredPreparation);
}

#[test]
fn cancelled_download_with_queued_commit_finishes_atomic_replacement() {
    assert_cancelled_download_cleanup(CancelPoint::QueuedCommit);
}

#[derive(Clone, Copy)]
enum CancelPoint {
    QueuedPreparation,
    UndeliveredPreparation,
    QueuedCommit,
}

fn assert_cancelled_download_cleanup(cancel_at: CancelPoint) {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    fn occupy_pool() -> (std::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
        let (release, wait) = std::sync::mpsc::channel();
        let (entered, ready) = std::sync::mpsc::channel();
        let task = tokio::task::spawn_blocking(move || {
            entered.send(()).expect("signal occupied blocking pool");
            wait.recv_timeout(Duration::from_secs(10))
                .expect("release occupied blocking pool");
        });
        ready
            .recv_timeout(Duration::from_secs(10))
            .expect("blocking pool worker started");
        (release, task)
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .expect("single blocking worker runtime");
    runtime.block_on(async {
        let store = InMemoryCloudStore::default();
        let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store);
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.db");
        let target = dir.path().join("local.db");
        write(&source, b"remote generation two");
        cloud.upload(&source).await.unwrap();
        write(&target, b"local generation one");

        let mut download = Box::pin(cloud.download(&target));
        let mut context = Context::from_waker(Waker::noop());

        // Complete the real download's create_dir_all before queuing its file
        // preparation. The occupied worker makes both poll boundaries exact.
        let (release_directory, directory_blocker) = occupy_pool();
        assert!(matches!(
            download.as_mut().poll(&mut context),
            Poll::Pending
        ));
        release_directory.send(()).unwrap();
        directory_blocker.await.unwrap();
        tokio::task::spawn_blocking(|| {}).await.unwrap();

        let (release_file, file_blocker) = occupy_pool();
        assert!(matches!(
            download.as_mut().poll(&mut context),
            Poll::Pending
        ));
        if matches!(cancel_at, CancelPoint::QueuedPreparation) {
            drop(download);
            release_file.send(()).unwrap();
            file_blocker.await.unwrap();
        } else {
            release_file.send(()).unwrap();
            file_blocker.await.unwrap();
            tokio::task::spawn_blocking(|| {}).await.unwrap();
            if matches!(cancel_at, CancelPoint::QueuedCommit) {
                let (release_commit, commit_blocker) = occupy_pool();
                assert!(matches!(
                    download.as_mut().poll(&mut context),
                    Poll::Pending
                ));
                drop(download);
                release_commit.send(()).unwrap();
                commit_blocker.await.unwrap();
            } else {
                // Preparation finished, but its cleanup-owning result has not
                // been received by the cancelled download future.
                drop(download);
            }
        }
        // One blocking worker drains the queued file operation before this
        // fence, including disposal of a result whose caller was cancelled.
        tokio::task::spawn_blocking(|| {}).await.unwrap();

        let expected: &[u8] = if matches!(cancel_at, CancelPoint::QueuedCommit) {
            b"remote generation two"
        } else {
            b"local generation one"
        };
        assert_eq!(std::fs::read(&target).unwrap(), expected);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().contains(".download-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "orphaned download files: {leftovers:?}"
        );
    });
}

#[tokio::test]
async fn download_never_mutates_the_existing_file_in_place() {
    use std::io::Read;
    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store.clone());
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    let local = dir.path().join("local.db");
    write(&source, b"remote generation two");
    cloud.upload(&source).await.unwrap();
    write(&local, b"local generation one");

    // A reader that has the old file open (as an interrupted/concurrent
    // consumer would) must keep seeing the old bytes: the file is replaced by
    // rename, never truncated and rewritten.
    let mut held_open = std::fs::File::open(&local).unwrap();
    cloud.download(&local).await.unwrap();

    let mut seen = String::new();
    held_open.read_to_string(&mut seen).unwrap();
    assert_eq!(seen, "local generation one", "file was rewritten in place");
    assert_eq!(std::fs::read(&local).unwrap(), b"remote generation two");
}

#[tokio::test]
async fn failed_download_leaves_no_temp_files_and_keeps_the_target() {
    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store.clone());
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    write(&source, b"remote bytes");
    cloud.upload(&source).await.unwrap();

    // The target path is a directory: replacing it must fail cleanly.
    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep.txt"), b"keep").unwrap();

    assert!(cloud.download(&target).await.is_err());

    assert!(target.join("keep.txt").exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.contains(".download-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

#[tokio::test]
async fn download_refuses_a_target_with_hot_sqlite_side_files() {
    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store.clone());
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    write(&source, b"remote bytes");
    cloud.upload(&source).await.unwrap();

    for suffix in ["-wal", "-shm", "-journal"] {
        let target = dir.path().join(format!("live{suffix}.db"));
        write(&target, b"local database");
        let side = dir.path().join(format!("live{suffix}.db{suffix}"));
        write(&side, b"hot state");

        let error = cloud.download(&target).await.unwrap_err();

        assert!(error.to_string().contains("hot"), "{suffix}: {error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"local database");
    }

    // An empty -wal (clean checkpoint) is not hot.
    let clean = dir.path().join("clean.db");
    write(&clean, b"old");
    write(&dir.path().join("clean.db-wal"), b"");
    cloud.download(&clean).await.unwrap();
    assert_eq!(std::fs::read(&clean).unwrap(), b"remote bytes");
}

#[tokio::test]
async fn download_checked_refuses_the_live_database() {
    let storage_dir = tempfile::tempdir().unwrap();
    let live = storage_dir.path().join("live.db");
    let storage = crate::storage::Storage::open(crate::types::StorageConfig {
        db_path: live.to_string_lossy().into_owned(),
        storage_mode: crate::types::StorageMode::Local,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 5000,
    })
    .unwrap();
    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store);
    let source = storage_dir.path().join("source.db");
    write(&source, b"remote bytes");
    cloud.upload(&source).await.unwrap();

    let error = cloud.download_checked(&live, &storage).await.unwrap_err();

    assert!(
        error.to_string().to_lowercase().contains("active"),
        "{error}"
    );
    let other = storage_dir.path().join("elsewhere.db");
    cloud.download_checked(&other, &storage).await.unwrap();
    assert_eq!(std::fs::read(&other).unwrap(), b"remote bytes");
}

#[tokio::test]
async fn worker_pull_refuses_to_overwrite_its_own_live_database() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live.db");
    let conn = rusqlite::Connection::open(&live).unwrap();
    run_migrations(&conn).unwrap();
    let conn = Arc::new(PlMutex::new(conn));
    let store = InMemoryCloudStore::default();
    let seed = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let src = dir.path().join("src.db");
    write(&src, b"remote bytes");
    seed.upload(&src).await.unwrap();

    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store);
    let worker = SyncWorker::start_with_cloud(live.clone(), cloud, 50, conn.clone());
    worker.sync(SyncDirection::Pull, false).await.unwrap();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_error.is_some()).await;

    let error = get_sync_status(&conn.lock()).unwrap().last_error.unwrap();
    assert!(error.contains("live database"), "{error}");
    assert_ne!(std::fs::read(&live).unwrap(), b"remote bytes");
    worker.stop().await.unwrap();
}

#[tokio::test]
async fn worker_bidirectional_refuses_divergent_remote_snapshot() {
    assert_bidirectional_refuses_transfer(false).await;
}

#[tokio::test]
async fn worker_bidirectional_refuses_transfer_on_metadata_timeout() {
    assert_bidirectional_refuses_transfer(true).await;
}

async fn assert_bidirectional_refuses_transfer(time_out_metadata: bool) {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local.db");
    let remote = dir.path().join("remote.db");
    write(&local, b"local snapshot");
    write(&remote, b"divergent remote snapshot");

    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    cloud.upload(&remote).await.unwrap();
    let original = store.snapshot().unwrap();
    let put_attempts = store.put_attempts();
    if time_out_metadata {
        store.time_out_next_head();
    }

    let conn = state_conn();
    let worker = SyncWorker::start_with_cloud(local.clone(), cloud, 50, conn.clone());
    worker
        .sync(SyncDirection::Bidirectional, time_out_metadata)
        .await
        .unwrap();
    // Stop is ordered behind the command and acknowledges completion. It must
    // not overwrite either snapshot after a conflict or failed metadata read.
    worker.stop().await.unwrap();
    let status = get_sync_status(&conn.lock()).unwrap();
    let error = status.last_error.as_deref().expect("failed reconciliation");
    let expected = if time_out_metadata {
        "timed out"
    } else {
        "conflict"
    };
    assert!(error.contains(expected), "{error}");
    assert!(!status.is_syncing && status.last_sync.is_none());
    assert_eq!(
        store.put_attempts(),
        put_attempts,
        "unexpected upload attempt"
    );
    let after = store.snapshot().unwrap();
    assert_eq!(after.etag, original.etag);
    assert_eq!(after.body, original.body);
    assert_eq!(std::fs::read(&local).unwrap(), b"local snapshot");
}

#[tokio::test]
async fn upload_refuses_a_target_with_hot_sqlite_side_files() {
    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store.clone());
    let dir = tempfile::tempdir().unwrap();

    for suffix in ["-wal", "-shm", "-journal"] {
        let source = dir.path().join(format!("live{suffix}.db"));
        write(&source, b"local database");
        let side = dir.path().join(format!("live{suffix}.db{suffix}"));
        write(&side, b"hot state");

        let error = cloud.upload(&source).await.unwrap_err();

        assert!(error.to_string().contains("hot"), "{suffix}: {error}");
        assert!(store.snapshot().is_none(), "{suffix}: remote was written");
    }

    // An empty -wal (clean checkpoint) is not hot.
    let clean = dir.path().join("clean.db");
    write(&clean, b"clean database bytes");
    write(&dir.path().join("clean.db-wal"), b"");
    cloud.upload(&clean).await.unwrap();
    assert_eq!(store.snapshot().unwrap().body, b"clean database bytes");
}

#[tokio::test]
async fn upload_checked_refuses_the_live_database() {
    let storage_dir = tempfile::tempdir().unwrap();
    let live = storage_dir.path().join("live.db");
    let storage = crate::storage::Storage::open(crate::types::StorageConfig {
        db_path: live.to_string_lossy().into_owned(),
        storage_mode: crate::types::StorageMode::Local,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 5000,
    })
    .unwrap();
    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store.clone());

    let error = cloud.upload_checked(&live, &storage).await.unwrap_err();

    assert!(
        error.to_string().to_lowercase().contains("active"),
        "{error}"
    );
    assert!(store.snapshot().is_none());

    let other = storage_dir.path().join("elsewhere.db");
    write(&other, b"closed copy bytes");
    cloud.upload_checked(&other, &storage).await.unwrap();
    assert_eq!(store.snapshot().unwrap().body, b"closed copy bytes");
}

#[tokio::test]
async fn upload_snapshot_uploads_committed_wal_rows_without_touching_live_file() {
    let storage_dir = tempfile::tempdir().unwrap();
    let live = storage_dir.path().join("live.db");
    let storage = crate::storage::Storage::open(crate::types::StorageConfig {
        db_path: live.to_string_lossy().into_owned(),
        storage_mode: crate::types::StorageMode::Local,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 5000,
    })
    .unwrap();
    storage
        .with_connection(|c| {
            c.execute_batch(
                "CREATE TABLE snapshot_probe(v TEXT); INSERT INTO snapshot_probe VALUES('wal-row');",
            )?;
            Ok(())
        })
        .unwrap();

    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "path.db", store);
    let uploaded = cloud.upload_snapshot(&storage).await.unwrap();
    assert!(uploaded > 0);

    let restored = storage_dir.path().join("restored.db");
    cloud.download(&restored).await.unwrap();
    let conn = rusqlite::Connection::open(&restored).unwrap();
    let value: String = conn
        .query_row("SELECT v FROM snapshot_probe", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "wal-row");
}

#[tokio::test]
async fn worker_push_snapshots_live_database_without_dropping_wal_or_failing_on_hot_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live.db");
    let conn = rusqlite::Connection::open(&live).unwrap();
    conn.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    run_migrations(&conn).unwrap();
    conn.execute_batch(
        "CREATE TABLE worker_probe(v TEXT); INSERT INTO worker_probe VALUES('live-wal-row');",
    )
    .unwrap();
    assert!(dir.path().join("live.db-wal").exists());

    let conn = Arc::new(PlMutex::new(conn));
    let store = InMemoryCloudStore::default();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker = SyncWorker::start_with_cloud(live.clone(), cloud, 50, conn.clone());
    worker.sync(SyncDirection::Push, false).await.unwrap();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_sync.is_some()).await;

    let status = get_sync_status(&conn.lock()).unwrap();
    assert!(status.last_sync.is_some());
    assert!(status.last_error.is_none(), "{:?}", status.last_error);

    let reader = CloudStorage::test_fixture_plaintext("bucket", "p.db", store);
    let restored = dir.path().join("restored.db");
    reader.download(&restored).await.unwrap();
    let restored_conn = rusqlite::Connection::open(&restored).unwrap();
    let value: String = restored_conn
        .query_row("SELECT v FROM worker_probe", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "live-wal-row");
    worker.stop().await.unwrap();
}

#[tokio::test]
async fn worker_push_only_acknowledges_pending_changes_in_its_snapshot() {
    use crate::storage::{
        queries::get_memory_readonly, sqlite_backend::SqliteBackend, StorageBackend,
    };
    use crate::types::{CreateMemoryInput, StorageConfig, StorageMode};

    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live.db");
    let writer = SqliteBackend::new(StorageConfig {
        db_path: live.to_str().unwrap().to_string(),
        storage_mode: StorageMode::Local,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 50,
    })
    .unwrap();
    let create = |content: &str| {
        writer
            .create_memory(CreateMemoryInput {
                content: content.to_string(),
                defer_embedding: true,
                ..CreateMemoryInput::default()
            })
            .unwrap()
            .id
    };
    let included = create("Included in the first snapshot");
    create("Also included in the first snapshot");
    let conn = Arc::new(PlMutex::new(rusqlite::Connection::open(&live).unwrap()));
    assert_eq!(get_sync_status(&conn.lock()).unwrap().pending_changes, 2);

    let store = InMemoryCloudStore::default();
    let put_gate = store.gate_next_put();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker = SyncWorker::start_with_cloud(live, cloud, 50, conn.clone());
    worker.sync(SyncDirection::Push, false).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), put_gate.arrived.notified())
        .await
        .expect("snapshot should reach the offline cloud boundary");

    let later = create("Committed while the first snapshot was uploading");
    assert_eq!(get_sync_status(&conn.lock()).unwrap().pending_changes, 3);
    put_gate.resume.notify_one();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_sync.is_some()).await;

    let reader = CloudStorage::test_fixture_plaintext("bucket", "p.db", store);
    let restored = dir.path().join("restored.db");
    reader.download(&restored).await.unwrap();
    {
        let copy = rusqlite::Connection::open(&restored).unwrap();
        assert!(get_memory_readonly(&copy, included).is_ok());
        assert!(matches!(
            get_memory_readonly(&copy, later),
            Err(EngramError::NotFound(_))
        ));
    }
    assert_eq!(get_sync_status(&conn.lock()).unwrap().pending_changes, 1);

    worker.sync(SyncDirection::Push, false).await.unwrap();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().pending_changes == 0).await;
    reader.download(&restored).await.unwrap();
    assert!(get_memory_readonly(&rusqlite::Connection::open(&restored).unwrap(), later).is_ok());
    worker.stop().await.unwrap();
}

#[tokio::test]
async fn repeated_upload_is_idempotent_and_the_object_stays_readable() {
    let store = InMemoryCloudStore::default();
    let cloud =
        CloudStorage::test_fixture("bucket", "path.db", provider_from_byte(5), store.clone());
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    let restored = dir.path().join("restored.db");
    write(&source, b"payload that is retried");

    let first = cloud.upload(&source).await.unwrap();
    let retry = cloud.upload(&source).await.unwrap();
    cloud.download(&restored).await.unwrap();

    assert_eq!(first, retry);
    assert_eq!(
        std::fs::read(&restored).unwrap(),
        b"payload that is retried"
    );
}

#[tokio::test]
async fn concurrent_writers_never_corrupt_the_remote_object() {
    let store = InMemoryCloudStore::default();
    let dir = tempfile::tempdir().unwrap();
    let a_src = dir.path().join("a.db");
    let b_src = dir.path().join("b.db");
    write(&a_src, b"writer A payload");
    write(&b_src, b"writer B payload");
    let a = CloudStorage::test_fixture("bucket", "p.db", provider_from_byte(9), store.clone());
    let b = CloudStorage::test_fixture("bucket", "p.db", provider_from_byte(9), store.clone());

    let (ra, rb) = tokio::join!(a.upload(&a_src), b.upload(&b_src));

    assert!(
        ra.is_ok() || rb.is_ok(),
        "someone must win: {ra:?} / {rb:?}"
    );
    let restored = dir.path().join("restored.db");
    a.download(&restored)
        .await
        .expect("remote stays decryptable");
    let bytes = std::fs::read(&restored).unwrap();
    assert!(
        bytes == b"writer A payload" || bytes == b"writer B payload",
        "remote object is a torn mix: {bytes:?}"
    );
}

// ── worker: restart + retry ─────────────────────────────────────────────

fn state_conn() -> Arc<PlMutex<rusqlite::Connection>> {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    run_migrations(&conn).unwrap();
    Arc::new(PlMutex::new(conn))
}

#[tokio::test]
async fn worker_start_clears_is_syncing_left_by_an_interrupted_process() {
    let conn = state_conn();
    conn.lock()
        .execute("UPDATE sync_state SET is_syncing = 1 WHERE id = 1", [])
        .unwrap();
    assert!(get_sync_status(&conn.lock()).unwrap().is_syncing);

    let dir = tempfile::tempdir().unwrap();
    let cloud =
        CloudStorage::test_fixture_plaintext("bucket", "path.db", InMemoryCloudStore::default());
    let worker = SyncWorker::start_with_cloud(dir.path().join("db"), cloud, 50, conn.clone());

    let status = get_sync_status(&conn.lock()).unwrap();
    assert!(!status.is_syncing, "stale is_syncing survived a restart");
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("interrupted")),
        "the interruption must stay visible: {:?}",
        status.last_error
    );
    worker.stop().await.unwrap();
}

#[tokio::test]
async fn restart_records_the_interruption_even_after_an_earlier_error() {
    let conn = state_conn();
    conn.lock()
        .execute(
            "UPDATE sync_state SET is_syncing = 1, last_error = 'earlier network failure' WHERE id = 1",
            [],
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cloud =
        CloudStorage::test_fixture_plaintext("bucket", "path.db", InMemoryCloudStore::default());
    let worker = SyncWorker::start_with_cloud(dir.path().join("db"), cloud, 50, conn.clone());

    let status = get_sync_status(&conn.lock()).unwrap();
    let error = status.last_error.expect("error recorded");
    assert!(error.contains("earlier network failure"), "{error}");
    assert!(error.contains("interrupted"), "interruption lost: {error}");
    assert!(!status.is_syncing);
    worker.stop().await.unwrap();
}

#[test]
fn explicit_sync_outcome_resets_or_clears_the_retry_state() {
    let debounce = Duration::from_millis(100);
    let t0 = Instant::now();
    let mut tracker = DirtyTracker::new(debounce);
    for _ in 0..3 {
        tracker.mark_dirty(t0);
        tracker.on_failure(t0);
    }
    // A successful explicit Sync proves the remote works: backoff resets.
    tracker.on_explicit_sync(true);
    tracker.mark_dirty(t0);
    assert!(
        tracker.is_due(t0 + debounce),
        "backoff survived a successful sync"
    );

    // A failed explicit Sync drops the pending marker without scheduling a retry.
    tracker.mark_dirty(t0);
    tracker.on_explicit_sync(false);
    assert!(!tracker.is_due(t0 + Duration::from_secs(3600)));
}

#[tokio::test]
async fn failed_debounced_push_is_retried_and_clears_the_error_on_success() {
    // The remote holds an object this client may not overwrite, so the first
    // push is refused; once it is gone the retry must succeed on its own.
    let store = InMemoryCloudStore::default();
    let foreign =
        CloudStorage::test_fixture("bucket", "p.db", provider_from_byte(1), store.clone());
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("local.db");
    write(&db, b"local database bytes");
    foreign.upload(&db).await.unwrap();

    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker = SyncWorker::start_with_cloud(db.clone(), cloud, 40, conn.clone());
    worker.mark_dirty().await.unwrap();

    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_error.is_some()).await;
    assert!(get_sync_status(&conn.lock()).unwrap().last_sync.is_none());

    store.delete();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_sync.is_some()).await;
    let status = get_sync_status(&conn.lock()).unwrap();
    assert!(status.last_error.is_none(), "{:?}", status.last_error);
    worker.stop().await.unwrap();
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    for _ in 0..200 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("condition not reached within 5s");
}

#[test]
fn retry_policy_backs_off_exponentially_and_gives_up_after_the_cap() {
    let debounce = Duration::from_millis(100);
    let mut tracker = DirtyTracker::new(debounce);
    let t0 = Instant::now();
    tracker.mark_dirty(t0);
    assert!(!tracker.is_due(t0 + Duration::from_millis(99)));
    assert!(tracker.is_due(t0 + debounce));

    // 1st failure: next attempt after 2x debounce, measured from the failure.
    assert_eq!(tracker.on_failure(t0), RetryDecision::Retry);
    assert!(!tracker.is_due(t0 + Duration::from_millis(199)));
    assert!(tracker.is_due(t0 + Duration::from_millis(200)));
    // 2nd failure: 4x.
    assert_eq!(tracker.on_failure(t0), RetryDecision::Retry);
    assert!(!tracker.is_due(t0 + Duration::from_millis(399)));
    assert!(tracker.is_due(t0 + Duration::from_millis(400)));

    // Attempts are bounded: after MAX_PUSH_ATTEMPTS the tracker stops asking.
    let mut last = RetryDecision::Retry;
    for _ in 2..MAX_PUSH_ATTEMPTS {
        last = tracker.on_failure(t0);
    }
    assert_eq!(last, RetryDecision::GiveUp);
    assert!(
        !tracker.is_due(t0 + Duration::from_secs(3600)),
        "no retry without a new change"
    );

    // A new change re-arms it, still with the capped backoff, and success resets.
    tracker.mark_dirty(t0);
    assert!(tracker.is_due(t0 + MAX_BACKOFF));
    tracker.on_success();
    tracker.mark_dirty(t0);
    assert!(tracker.is_due(t0 + debounce));
}

#[tokio::test]
async fn explicit_sync_is_not_retried_automatically() {
    // One-shot Sync against a refused remote records the failure once and the
    // worker then stays idle (no hidden retry loop).
    let store = InMemoryCloudStore::default();
    let foreign =
        CloudStorage::test_fixture("bucket", "p.db", provider_from_byte(1), store.clone());
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("local.db");
    write(&db, b"local");
    foreign.upload(&db).await.unwrap();
    let before = store.snapshot().unwrap();

    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker = SyncWorker::start_with_cloud(db, cloud, 20, conn.clone());
    worker.sync(SyncDirection::Push, false).await.unwrap();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_error.is_some()).await;

    store.delete();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        get_sync_status(&conn.lock()).unwrap().last_sync.is_none(),
        "an explicit Sync must not be retried behind the caller's back"
    );
    assert!(store.snapshot().is_none());
    assert!(before.etag.is_some());
    worker.stop().await.unwrap();
}

// ── worker: ADR-06 Bidirectional + force (V-13 / V-14) ──────────────────

#[tokio::test]
async fn v13_bidirectional_refuses_live_database() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live.db");
    let conn = rusqlite::Connection::open(&live).unwrap();
    run_migrations(&conn).unwrap();
    let conn = Arc::new(PlMutex::new(conn));

    let store = InMemoryCloudStore::default();
    let seed = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let src = dir.path().join("src.db");
    write(&src, b"remote newer snapshot");
    seed.upload(&src).await.unwrap();

    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker = SyncWorker::start_with_cloud(live.clone(), cloud, 50, conn.clone());
    worker
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_error.is_some()).await;

    let error = get_sync_status(&conn.lock()).unwrap().last_error.unwrap();
    assert!(
        error.contains("live database"),
        "expected live database refusal, got: {error}"
    );
    assert_eq!(
        store.snapshot().unwrap().body,
        b"remote newer snapshot",
        "live bidirectional refusal must never overwrite remote"
    );

    // Stopping the worker after live-DB refusal must NOT trigger an unsolicited Push,
    // overwrite remote, create a baseline sidecar, or clear sync_state.last_error.
    worker.stop().await.unwrap();
    assert_eq!(
        store.snapshot().unwrap().body,
        b"remote newer snapshot",
        "worker.stop() after live-DB refusal must preserve remote snapshot"
    );
    assert!(
        !dir.path().join(".live.db.engram-sync-baseline").exists(),
        "failed live-DB bidirectional sync must not write a baseline sidecar on stop()"
    );
    assert!(
        get_sync_status(&conn.lock())
            .unwrap()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("live database")),
        "worker.stop() must not erase sync_state.last_error"
    );
}

#[tokio::test]
async fn v13_bidirectional_bootstraps_push_then_pull_then_pulls_remote_advance_and_pushes_local_advance(
) {
    let store = InMemoryCloudStore::default();

    // Node A creates local_a (v1) while remote is absent -> Bidirectional pushes v1.
    let dir_a = tempfile::tempdir().unwrap();
    let db_a = dir_a.path().join("engram.db");
    write(&db_a, b"SQLite format 3\0generation-1");
    let conn_a = state_conn();
    let cloud_a = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker_a = SyncWorker::start_with_cloud(db_a.clone(), cloud_a, 50, conn_a.clone());
    worker_a
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn_a.lock()).unwrap().last_sync.is_some()).await;
    assert_eq!(
        store.snapshot().unwrap().body,
        b"SQLite format 3\0generation-1"
    );

    // Node B has no local file yet -> Bidirectional pulls v1 from remote.
    let dir_b = tempfile::tempdir().unwrap();
    let db_b = dir_b.path().join("engram.db");
    let conn_b = state_conn();
    let cloud_b = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker_b = SyncWorker::start_with_cloud(db_b.clone(), cloud_b, 50, conn_b.clone());
    worker_b
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn_b.lock()).unwrap().last_sync.is_some()).await;
    assert_eq!(
        std::fs::read(&db_b).unwrap(),
        b"SQLite format 3\0generation-1"
    );

    // Node B advances locally to v2 -> Bidirectional pushes v2.
    conn_b
        .lock()
        .execute("UPDATE sync_state SET last_sync = NULL WHERE id = 1", [])
        .unwrap();
    write(&db_b, b"SQLite format 3\0generation-2-from-B");
    worker_b
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn_b.lock()).unwrap().last_sync.is_some()).await;
    assert_eq!(
        store.snapshot().unwrap().body,
        b"SQLite format 3\0generation-2-from-B"
    );

    // Node A has NOT changed locally (still v1), while remote is now v2 ->
    // Bidirectional MUST PULL v2 onto Node A (never push stale v1 over v2!).
    conn_a
        .lock()
        .execute("UPDATE sync_state SET last_sync = NULL WHERE id = 1", [])
        .unwrap();
    worker_a
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn_a.lock()).unwrap().last_sync.is_some()).await;
    assert_eq!(
        std::fs::read(&db_a).unwrap(),
        b"SQLite format 3\0generation-2-from-B",
        "Node A must pull remote advance instead of pushing stale v1"
    );
    assert_eq!(
        store.snapshot().unwrap().body,
        b"SQLite format 3\0generation-2-from-B"
    );
    worker_a.stop().await.unwrap();
    worker_b.stop().await.unwrap();
}

#[tokio::test]
async fn v13_v14_bidirectional_detects_divergence_and_unlinked_conflict_unless_forced() {
    let store = InMemoryCloudStore::default();

    // Unlinked local + remote with different bytes and no baseline -> conflict when force=false.
    let seed_dir = tempfile::tempdir().unwrap();
    let seed_file = seed_dir.path().join("seed.db");
    write(&seed_file, b"SQLite format 3\0remote-independent");
    CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone())
        .upload(&seed_file)
        .await
        .unwrap();

    let dir_a = tempfile::tempdir().unwrap();
    let db_a = dir_a.path().join("engram.db");
    write(&db_a, b"SQLite format 3\0local-independent");
    let conn_a = state_conn();
    let cloud_a = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker_a = SyncWorker::start_with_cloud(db_a.clone(), cloud_a, 50, conn_a.clone());

    worker_a
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| {
        get_sync_status(&conn_a.lock())
            .unwrap()
            .last_error
            .is_some()
    })
    .await;
    let err = get_sync_status(&conn_a.lock()).unwrap().last_error.unwrap();
    assert!(
        err.contains("conflict"),
        "expected conflict error on unlinked divergence, got: {err}"
    );
    assert_eq!(
        store.snapshot().unwrap().body,
        b"SQLite format 3\0remote-independent",
        "remote must stay untouched on conflict"
    );
    assert_eq!(
        std::fs::read(&db_a).unwrap(),
        b"SQLite format 3\0local-independent",
        "local must stay untouched on conflict"
    );

    // With force=true, local explicitly resolves the conflict by conditional push,
    // establishing the shared baseline.
    worker_a
        .sync(SyncDirection::Bidirectional, true)
        .await
        .unwrap();
    wait_until(|| {
        get_sync_status(&conn_a.lock())
            .unwrap()
            .last_error
            .is_none()
    })
    .await;
    assert_eq!(
        store.snapshot().unwrap().body,
        b"SQLite format 3\0local-independent"
    );

    // Now simulate true two-way divergence from that shared baseline:
    // external writer updates remote to v_remote_2 while Node A updates local to v_local_2.
    write(&seed_file, b"SQLite format 3\0remote-diverged-2");
    CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone())
        .upload(&seed_file)
        .await
        .unwrap();
    write(&db_a, b"SQLite format 3\0local-diverged-2");

    worker_a
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| {
        get_sync_status(&conn_a.lock())
            .unwrap()
            .last_error
            .is_some()
    })
    .await;
    let div_err = get_sync_status(&conn_a.lock()).unwrap().last_error.unwrap();
    assert!(
        div_err.contains("conflict"),
        "expected two-way conflict error, got: {div_err}"
    );
    assert_eq!(
        store.snapshot().unwrap().body,
        b"SQLite format 3\0remote-diverged-2"
    );

    // Stopping worker_a right after a rejected two-way conflict MUST NOT push local-diverged-2,
    // advance the baseline sidecar, or erase last_error!
    let baseline_path = dir_a.path().join(".engram.db.engram-sync-baseline");
    let baseline_before_stop = std::fs::read_to_string(&baseline_path).unwrap();
    worker_a.stop().await.unwrap();
    assert_eq!(
        store.snapshot().unwrap().body,
        b"SQLite format 3\0remote-diverged-2",
        "worker.stop() after Bidirectional conflict must never overwrite remote"
    );
    assert_eq!(
        std::fs::read_to_string(&baseline_path).unwrap(),
        baseline_before_stop,
        "worker.stop() after Bidirectional conflict must preserve shared baseline"
    );
    assert!(
        get_sync_status(&conn_a.lock())
            .unwrap()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("conflict")),
        "worker.stop() after Bidirectional conflict must preserve last_error"
    );
}

#[tokio::test]
async fn v14_bidirectional_preserves_baseline_across_worker_restart_and_fails_closed_on_remote_error(
) {
    let store = InMemoryCloudStore::default();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("engram.db");
    write(&db, b"SQLite format 3\0v1");

    // Worker 1 bootstraps remote v1, then exits.
    {
        let conn1 = state_conn();
        let cloud1 = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
        let w1 = SyncWorker::start_with_cloud(db.clone(), cloud1, 50, conn1.clone());
        w1.sync(SyncDirection::Bidirectional, false).await.unwrap();
        wait_until(|| get_sync_status(&conn1.lock()).unwrap().last_sync.is_some()).await;
    }

    // Remote advances externally to v2 while local db stays at v1.
    let ext_dir = tempfile::tempdir().unwrap();
    let ext_db = ext_dir.path().join("ext.db");
    write(&ext_db, b"SQLite format 3\0v2-remote");
    CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone())
        .upload(&ext_db)
        .await
        .unwrap();

    // Fresh Worker 2 (simulating process restart) loads persisted sidecar baseline
    // and pulls v2-remote without needing force=true.
    let conn2 = state_conn();
    let cloud2 = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let w2 = SyncWorker::start_with_cloud(db.clone(), cloud2, 50, conn2.clone());
    w2.sync(SyncDirection::Bidirectional, false).await.unwrap();
    wait_until(|| get_sync_status(&conn2.lock()).unwrap().last_sync.is_some()).await;
    assert_eq!(std::fs::read(&db).unwrap(), b"SQLite format 3\0v2-remote");

    // V-14: If remote holds an unreadable/encrypted object that plaintext mode rejects,
    // Bidirectional MUST fail closed and NEVER overwrite remote with local!
    store.delete();
    let foreign_src = ext_dir.path().join("encrypted.db");
    write(&foreign_src, b"SQLite format 3\0secret-encrypted");
    CloudStorage::test_fixture("bucket", "p.db", provider_from_byte(7), store.clone())
        .upload(&foreign_src)
        .await
        .unwrap();
    let encrypted_etag = store.snapshot().unwrap().etag.clone();

    write(&db, b"SQLite format 3\0local-attempt");
    w2.sync(SyncDirection::Bidirectional, true).await.unwrap();
    wait_until(|| get_sync_status(&conn2.lock()).unwrap().last_error.is_some()).await;
    assert_eq!(
        store.snapshot().unwrap().etag,
        encrypted_etag,
        "remote validation error in Bidirectional must never fall through to push"
    );
    w2.stop().await.unwrap();
    assert_eq!(
        store.snapshot().unwrap().etag,
        encrypted_etag,
        "worker.stop() after remote validation error must preserve remote object"
    );
    assert!(
        get_sync_status(&conn2.lock()).unwrap().last_error.is_some(),
        "worker.stop() must preserve last_error after remote validation failure"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn baseline_sidecar_enforces_0600_mode_and_refuses_symlinks_on_load_and_save() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let store = InMemoryCloudStore::default();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("engram.db");
    let sidecar = dir.path().join(".engram.db.engram-sync-baseline");
    write(&db, b"SQLite format 3\0v1");

    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker = SyncWorker::start_with_cloud(db.clone(), cloud, 50, conn.clone());
    worker
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn.lock()).unwrap().last_sync.is_some()).await;
    worker.stop().await.unwrap();

    let mode = std::fs::symlink_metadata(&sidecar)
        .expect("baseline sidecar created")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "baseline sidecar must be owner-only 0600, got {mode:03o}"
    );

    // Replace sidecar with a symlink pointing to a victim file:
    // 1) load_sync_baseline must refuse the symlink (treating local+remote divergence as unlinked conflict);
    // 2) save_sync_baseline (on force=true) must refuse to overwrite the symlink or clobber the victim file!
    let victim = dir.path().join("victim.json");
    let saved_json = std::fs::read(&sidecar).unwrap();
    write(&victim, &saved_json);
    std::fs::remove_file(&sidecar).unwrap();
    symlink(&victim, &sidecar).unwrap();

    // Advance remote externally so if load_sync_baseline followed the symlink, Node would Pull;
    // because load_sync_baseline refuses the symlink with O_NOFOLLOW, local+remote look unlinked -> conflict!
    let ext = dir.path().join("ext.db");
    write(&ext, b"SQLite format 3\0v2-remote");
    CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone())
        .upload(&ext)
        .await
        .unwrap();

    let conn2 = state_conn();
    let cloud2 = CloudStorage::test_fixture_plaintext("bucket", "p.db", store.clone());
    let worker2 = SyncWorker::start_with_cloud(db.clone(), cloud2, 50, conn2.clone());
    worker2
        .sync(SyncDirection::Bidirectional, false)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn2.lock()).unwrap().last_error.is_some()).await;
    let err = get_sync_status(&conn2.lock()).unwrap().last_error.unwrap();
    assert!(
        err.contains("conflict"),
        "symlink baseline sidecar must be refused on load, producing unlinked conflict: {err}"
    );

    // Force push succeeds remotely, and save_sync_baseline must NOT follow the symlink to clobber `victim`!
    write(&db, b"SQLite format 3\0v3-forced");
    worker2
        .sync(SyncDirection::Bidirectional, true)
        .await
        .unwrap();
    wait_until(|| get_sync_status(&conn2.lock()).unwrap().last_error.is_none()).await;
    worker2.stop().await.unwrap();

    assert!(
        std::fs::symlink_metadata(&sidecar)
            .unwrap()
            .file_type()
            .is_symlink(),
        "symlink must remain untouched"
    );
    assert_eq!(
        std::fs::read(&victim).unwrap(),
        saved_json,
        "victim target of symlink must never be modified by save_sync_baseline"
    );
}
