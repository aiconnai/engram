//! Worker ticket tests using the in-process cloud fixture, with real SQLite bookkeeping.

use super::*;
use crate::storage::migrations::run_migrations;
use crate::sync::{
    get_sync_outcome, get_sync_status, SyncBookkeepingObservation, SyncDirection,
    SyncTransferObservation, SyncWorker,
};
use parking_lot::Mutex;
use rusqlite::Connection;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(5);

fn state_conn() -> Arc<Mutex<Connection>> {
    let conn = Connection::open_in_memory().unwrap();
    run_migrations(&conn).unwrap();
    Arc::new(Mutex::new(conn))
}

#[test]
fn terminal_result_survives_reopening_the_state_database() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.db");
    let path = dir.path().join("copy.db");
    std::fs::write(&path, b"snapshot payload").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (push_id, pull_id, interrupted_id) = runtime.block_on(async {
        let conn = Connection::open(&state).unwrap();
        run_migrations(&conn).unwrap();
        let store = InMemoryCloudStore::default();
        let cloud = CloudStorage::test_fixture_plaintext("bucket", "key", store.clone());
        let worker = SyncWorker::start_with_cloud(path, cloud, 50, Arc::new(Mutex::new(conn)));
        let mut ids = Vec::new();
        for direction in [SyncDirection::Push, SyncDirection::Pull] {
            let ticket = worker.sync_tracked(direction, false).await.unwrap();
            ids.push(ticket.id());
            let result = timeout(DEADLINE, ticket.wait()).await.unwrap().unwrap();
            assert_eq!(result.transfer.unwrap(), 16);
            result.bookkeeping.unwrap();
        }
        let gate = store.gate_next_put();
        let interrupted = worker
            .sync_tracked(SyncDirection::Push, false)
            .await
            .unwrap();
        timeout(DEADLINE, gate.arrived.notified()).await.unwrap();
        (ids[0], ids[1], interrupted.id())
    });
    // Cancel the blocked worker before it finishes so it cannot write a
    // terminal observation, regardless of the old aggregate syncing flag.
    drop(runtime);

    let reopened =
        Connection::open_with_flags(&state, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    for (id, direction) in [
        (push_id, SyncDirection::Push),
        (pull_id, SyncDirection::Pull),
    ] {
        let recorded = get_sync_outcome(&reopened, id)
            .unwrap()
            .expect("terminal observation survived reopening SQLite");
        assert_eq!(recorded.id, id);
        assert_eq!(recorded.direction, direction);
        assert_eq!(recorded.transfer, SyncTransferObservation::ReportedSuccess);
        assert_eq!(recorded.bookkeeping, SyncBookkeepingObservation::Updated);
    }
    assert!(get_sync_status(&reopened).unwrap().is_syncing);
    assert!(get_sync_outcome(&reopened, interrupted_id)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn tracked_failure_keeps_private_destination_out_of_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let store = InMemoryCloudStore::default();
    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("private-destination", "private-key", store);
    let worker =
        SyncWorker::start_with_cloud(dir.path().join("target.db"), cloud, 50, conn.clone());
    let ticket = worker
        .sync_tracked(SyncDirection::Pull, false)
        .await
        .unwrap();
    let id = ticket.id();
    let result = timeout(DEADLINE, ticket.wait()).await.unwrap().unwrap();
    assert!(result
        .transfer
        .unwrap_err()
        .to_string()
        .contains("private-destination"));
    result.bookkeeping.unwrap();

    let state = get_sync_status(&conn.lock()).unwrap();
    assert!(!state.is_syncing);
    let stored_error = state.last_error.unwrap();
    assert!(!stored_error.contains("private-destination"));
    assert!(!stored_error.contains("private-key"));
    let recorded = get_sync_outcome(&conn.lock(), id).unwrap().unwrap();
    assert_eq!(recorded.direction, SyncDirection::Pull);
    assert_eq!(
        recorded.transfer,
        SyncTransferObservation::SuccessNotReported
    );
    assert_eq!(recorded.bookkeeping, SyncBookkeepingObservation::Updated);
    let minimal_record: (Option<String>, i64, i64) = conn.lock().query_row(
        "SELECT error_message, traces_processed, memories_created FROM sync_tasks WHERE task_id = ?1",
        [format!("cloud-sync:{id}")],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!(minimal_record, (None, 0, 0));
}

#[tokio::test]
async fn failed_outcome_insert_does_not_reclassify_transfer_or_bookkeeping() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.db");
    std::fs::write(&path, b"transferred data").unwrap();
    let store = InMemoryCloudStore::default();
    let conn = state_conn();
    conn.lock()
        .execute_batch(
            "CREATE TRIGGER reject_tracked_outcome BEFORE INSERT ON sync_tasks
             BEGIN SELECT RAISE(ABORT, 'simulated local failure'); END;",
        )
        .unwrap();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "key", store.clone());
    let worker = SyncWorker::start_with_cloud(path, cloud, 50, conn.clone());
    let ticket = worker
        .sync_tracked(SyncDirection::Push, false)
        .await
        .unwrap();
    let id = ticket.id();
    let result = timeout(DEADLINE, ticket.wait()).await.unwrap().unwrap();
    assert_eq!(result.transfer.unwrap(), 16);
    result.bookkeeping.unwrap();
    assert_eq!(store.snapshot().unwrap().body, b"transferred data");
    assert!(get_sync_status(&conn.lock()).unwrap().last_sync.is_some());
    assert!(get_sync_outcome(&conn.lock(), id).unwrap().is_none());
}

#[test]
fn invalid_outcome_is_not_read_as_a_valid_observation() {
    let conn = state_conn();
    let conn = conn.lock();
    for (task_type, status, completed_at) in [
        (
            "langfuse_sync",
            "reported_success/updated",
            Some("2026-12-12T00:00:00Z"),
        ),
        ("cloud_push", "running", Some("2026-12-12T00:00:00Z")),
        (
            "cloud_pull",
            "reported_success/unknown",
            Some("2026-12-12T00:00:00Z"),
        ),
        ("cloud_push", "reported_success/updated", None),
        ("cloud_push", "reported_success/updated", Some("invalid")),
    ] {
        let id = uuid::Uuid::new_v4();
        conn.execute(
            "INSERT INTO sync_tasks (task_id, task_type, status, started_at, completed_at)
             VALUES (?1, ?2, ?3, '2026-12-12T00:00:00Z', ?4)",
            rusqlite::params![format!("cloud-sync:{id}"), task_type, status, completed_at],
        )
        .unwrap();
        assert!(matches!(
            get_sync_outcome(&conn, id),
            Err(EngramError::Storage(_))
        ));
    }
}

#[tokio::test]
async fn tickets_distinguish_acceptance_from_correlated_push_and_pull_completion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.db");
    let original = b"original snapshot";
    std::fs::write(&path, original).unwrap();
    let store = InMemoryCloudStore::default();
    let gate = store.gate_next_put();
    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "key", store.clone());
    let worker = SyncWorker::start_with_cloud(path.clone(), cloud, 50, conn.clone());

    let push = timeout(DEADLINE, worker.sync_tracked(SyncDirection::Push, false))
        .await
        .unwrap()
        .unwrap();
    timeout(DEADLINE, gate.arrived.notified()).await.unwrap();
    let pull = timeout(DEADLINE, worker.sync_tracked(SyncDirection::Pull, false))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(push.id(), pull.id());
    assert_eq!(push.direction(), SyncDirection::Push);
    assert_eq!(pull.direction(), SyncDirection::Pull);
    let pending = get_sync_status(&conn.lock()).unwrap();
    assert!(pending.is_syncing);
    assert!(pending.last_sync.is_none());
    assert!(store.snapshot().is_none());
    assert!(get_sync_outcome(&conn.lock(), push.id()).unwrap().is_none());
    assert!(get_sync_outcome(&conn.lock(), pull.id()).unwrap().is_none());

    // The upload already read these bytes; the separate pull cannot replace a directory.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    gate.resume.notify_one();
    let pull = timeout(DEADLINE, pull.wait()).await.unwrap().unwrap();
    let push = timeout(DEADLINE, push.wait()).await.unwrap().unwrap();
    assert!(matches!(pull.transfer, Err(EngramError::Io(_))));
    pull.bookkeeping.unwrap();
    assert_eq!(push.transfer.unwrap(), original.len() as u64);
    push.bookkeeping.unwrap();

    std::fs::remove_dir(&path).unwrap();
    let restore = worker
        .sync_tracked(SyncDirection::Pull, false)
        .await
        .unwrap();
    let completion = timeout(DEADLINE, restore.wait()).await.unwrap().unwrap();
    assert_eq!(completion.transfer.unwrap(), original.len() as u64);
    completion.bookkeeping.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert_eq!(store.put_attempts(), 1);
    assert!(!get_sync_status(&conn.lock()).unwrap().is_syncing);
    worker.stop().await.unwrap();
}

#[tokio::test]
async fn successful_transfer_is_not_a_successful_bookkeeping_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.db");
    std::fs::write(&path, b"transferred data").unwrap();
    let store = InMemoryCloudStore::default();
    let gate = store.gate_next_put();
    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "key", store.clone());
    let worker = SyncWorker::start_with_cloud(path, cloud, 50, conn.clone());

    let ticket = worker
        .sync_tracked(SyncDirection::Push, false)
        .await
        .unwrap();
    let id = ticket.id();
    timeout(DEADLINE, gate.arrived.notified()).await.unwrap();
    // A valid UPDATE that matches no row must not report successful bookkeeping.
    conn.lock()
        .execute("DELETE FROM sync_state WHERE id = 1", [])
        .unwrap();
    gate.resume.notify_one();

    let completion = timeout(DEADLINE, ticket.wait()).await.unwrap().unwrap();
    assert_eq!(completion.transfer.unwrap(), 16);
    assert!(matches!(
        completion.bookkeeping,
        Err(EngramError::Database(_))
    ));
    assert_eq!(store.snapshot().unwrap().body, b"transferred data");
    assert!(get_sync_status(&conn.lock()).is_err());
    let recorded = get_sync_outcome(&conn.lock(), id).unwrap().unwrap();
    assert_eq!(recorded.transfer, SyncTransferObservation::ReportedSuccess);
    assert_eq!(
        recorded.bookkeeping,
        SyncBookkeepingObservation::UpdateFailed
    );
    worker.stop().await.unwrap();
}

#[tokio::test]
async fn rejected_tracked_put_is_recorded_but_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.db");
    let other = dir.path().join("other.db");
    std::fs::write(&path, b"local snapshot").unwrap();
    std::fs::write(&other, b"concurrent snapshot").unwrap();
    let store = InMemoryCloudStore::default();
    let other_client = CloudStorage::test_fixture_plaintext("bucket", "key", store.clone());
    let gate = store.gate_next_put();
    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "key", store.clone());
    let worker = SyncWorker::start_with_cloud(path, cloud, 20, conn.clone());

    let ticket = worker
        .sync_tracked(SyncDirection::Push, false)
        .await
        .unwrap();
    timeout(DEADLINE, gate.arrived.notified()).await.unwrap();
    other_client.upload(&other).await.unwrap();
    gate.resume.notify_one();

    let completion = timeout(DEADLINE, ticket.wait()).await.unwrap().unwrap();
    assert!(matches!(
        completion.transfer,
        Err(EngramError::CloudStorage(_))
    ));
    completion.bookkeeping.unwrap();
    let status = get_sync_status(&conn.lock()).unwrap();
    assert!(!status.is_syncing);
    assert!(status.last_sync.is_none());
    assert!(status.last_error.is_some());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(store.put_attempts(), 2);
    assert_eq!(store.snapshot().unwrap().body, b"concurrent snapshot");
    worker.stop().await.unwrap();
}

#[tokio::test]
async fn rejected_enqueue_and_accepted_but_unreported_transfer_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.db");
    std::fs::write(&path, b"local snapshot").unwrap();
    let store = InMemoryCloudStore::default();
    let gate = store.gate_next_put();
    let conn = state_conn();
    let cloud = CloudStorage::test_fixture_plaintext("bucket", "key", store.clone());
    let worker = SyncWorker::start_with_cloud(path, cloud, 50, conn.clone());

    assert!(worker
        .sync_tracked(SyncDirection::Bidirectional, true)
        .await
        .is_err());
    let first = worker
        .sync_tracked(SyncDirection::Push, false)
        .await
        .unwrap();
    timeout(DEADLINE, gate.arrived.notified()).await.unwrap();
    // Poll once to enqueue Stop while the first push is held at the gate.
    // Stop cannot acknowledge until the worker has completed the push.
    let stop = worker.stop();
    tokio::pin!(stop);
    assert!(futures::poll!(&mut stop).is_pending());
    let queued_after_stop = worker
        .sync_tracked(SyncDirection::Pull, false)
        .await
        .unwrap();
    let queued_id = queued_after_stop.id();
    gate.resume.notify_one();
    timeout(DEADLINE, stop).await.unwrap().unwrap();

    let completion = timeout(DEADLINE, first.wait()).await.unwrap().unwrap();
    assert!(completion.transfer.is_ok());
    assert!(timeout(DEADLINE, queued_after_stop.wait())
        .await
        .unwrap()
        .is_none());
    assert!(worker
        .sync_tracked(SyncDirection::Pull, false)
        .await
        .is_err());
    assert_eq!(
        store.put_attempts(),
        1,
        "Stop must not re-upload an already completed push"
    );
    assert!(get_sync_outcome(&conn.lock(), queued_id).unwrap().is_none());
    let rows = conn
        .lock()
        .query_row("SELECT COUNT(*) FROM sync_tasks", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(
        rows, 1,
        "the dropped request must not write a ticket outcome"
    );
}
