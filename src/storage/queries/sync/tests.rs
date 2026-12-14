use super::*;
use crate::storage::Storage;

fn create_note(conn: &Connection, content: &str) -> Result<Memory> {
    create_memory(
        conn,
        &CreateMemoryInput {
            content: content.into(),
            memory_type: MemoryType::Note,
            ..Default::default()
        },
    )
}

#[test]
fn sync_delta_fails_instead_of_skipping_an_unreadable_live_row() {
    let source = Storage::open_in_memory().unwrap();
    let id = source
        .with_transaction(|conn| Ok(create_note(conn, "unreadable memory")?.id))
        .unwrap();
    source
        .with_connection(|conn| {
            conn.execute("UPDATE memories SET importance = X'00' WHERE id = ?", [id])?;
            assert!(
                matches!(
                    get_sync_delta(conn, 0),
                    Err(EngramError::Database(rusqlite::Error::InvalidColumnType(
                        ..
                    )))
                ),
                "must not return a continuation cursor for an unreadable live row"
            );

            conn.execute("UPDATE memories SET importance = 0.5 WHERE id = ?", [id])?;
            let recovered = get_sync_delta(conn, 0)?;
            assert_eq!(recovered.to_version, 1);
            assert_eq!(recovered.created[0].id, id);
            Ok(())
        })
        .unwrap();
}

#[test]
fn sync_delta_requires_snapshot_when_a_legacy_tombstone_has_no_memory_id() {
    let source = Storage::open_in_memory().unwrap();
    let id = source
        .with_transaction(|conn| Ok(create_note(conn, "legacy expired memory")?.id))
        .unwrap();
    source
        .with_transaction(|conn| {
            // Persist the former bulk cleanup format without depending on the
            // current cleanup producer, which should emit per-ID tombstones.
            conn.execute(
                "UPDATE memories SET valid_to = '2020-01-01T00:00:00Z' WHERE id = ?",
                [id],
            )?;
            let version = record_event(
                conn,
                MemoryEventType::Deleted,
                None,
                None,
                serde_json::json!({"action": "cleanup_expired", "affected_count": 1}),
            )?;
            assert_eq!(version, 2);
            conn.execute("UPDATE sync_state SET version = ? WHERE id = 1", [version])?;
            Ok(())
        })
        .unwrap();

    assert!(matches!(
        source.with_connection(|conn| get_sync_delta(conn, 1)),
        Err(EngramError::Sync(error)) if error.contains("full resync required")
    ));
    source
        .with_connection(|conn| {
            for bad in [
                "not JSON",
                r#"{"action":"garden_delete","deleted_memory_id":0}"#,
                r#"{"action":"garden_delete","deleted_memory_id":"1"}"#,
            ] {
                conn.execute("UPDATE memory_events SET data = ? WHERE id = 2", [bad])?;
                assert!(matches!(
                    get_sync_delta(conn, 1),
                    Err(EngramError::Sync(error)) if error.contains("full resync required")
                ));
            }
            Ok(())
        })
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let snapshot_path = dir.path().join("legacy-tombstone.db");
    source.vacuum_into(&snapshot_path).unwrap();
    let snapshot = Storage::open(StorageConfig {
        db_path: snapshot_path.to_str().unwrap().into(),
        ..source.config().clone()
    })
    .unwrap();
    let checkpoint = snapshot
        .with_connection(|conn| {
            assert!(matches!(
                get_memory_readonly(conn, id),
                Err(EngramError::NotFound(_))
            ));
            Ok(get_sync_version(conn)?.version)
        })
        .unwrap();
    assert_eq!(checkpoint, 2);
    let next = source
        .with_transaction(|conn| Ok(create_note(conn, "post-snapshot memory")?.id))
        .unwrap();
    let resumed = source
        .with_connection(|conn| get_sync_delta(conn, checkpoint))
        .unwrap();
    assert_eq!(resumed.from_version, 2);
    assert_eq!(resumed.to_version, 3);
    assert_eq!(resumed.created[0].id, next);
}

#[test]
fn sync_delta_uses_one_snapshot_for_head_events_and_rows() {
    let dir = tempfile::tempdir().unwrap();
    let config = StorageConfig {
        db_path: dir.path().join("wal-source.db").to_str().unwrap().into(),
        storage_mode: StorageMode::Local,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 5_000,
    };
    let reader = Storage::open(config.clone()).unwrap();
    let writer = Storage::open(config).unwrap();
    let first = writer
        .with_transaction(|conn| Ok(create_note(conn, "before writer commit")?.id))
        .unwrap();

    reader
        .with_connection(|conn| {
            let snapshot = conn.unchecked_transaction()?;
            assert_eq!(get_sync_version(&snapshot)?.version, 1);
            writer.with_transaction(|writer_conn| {
                delete_memory(writer_conn, first)?;
                create_note(writer_conn, "after writer commit")?;
                Ok(())
            })?;

            let old = get_sync_delta(&snapshot, 0)?;
            assert_eq!(old.to_version, 1);
            assert_eq!(old.created[0].content, "before writer commit");
            assert_eq!(old.created[0].access_count, 0);
            assert!(old.deleted.is_empty());
            snapshot.commit()?;

            let new = get_sync_delta(conn, old.to_version)?;
            assert_eq!((new.from_version, new.to_version), (1, 3));
            assert_eq!(new.created[0].content, "after writer commit");
            assert_eq!(new.deleted, [first]);
            Ok(())
        })
        .unwrap();
}

// Test-only example of applying a page to a local replica. The producer's
// read cursor is independent of the checkpoint written in this transaction.
fn apply_replica_page(conn: &mut Connection, page: &SyncDelta) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let checkpoint = replica_checkpoint(&tx);
    if checkpoint == page.to_version {
        return Ok(()); // This page is already committed.
    }
    assert_eq!(checkpoint, page.from_version);
    for memory in page.created.iter().chain(&page.updated) {
        tx.execute(
            "INSERT INTO replica_memories (id, content) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET content = excluded.content",
            params![memory.id, memory.content],
        )?;
    }
    for id in &page.deleted {
        tx.execute("DELETE FROM replica_memories WHERE id = ?", [id])?;
    }
    tx.execute("UPDATE checkpoint SET version = ?", [page.to_version])?;
    tx.commit()
}

fn replica_checkpoint(conn: &Connection) -> i64 {
    conn.query_row("SELECT version FROM checkpoint", [], |row| row.get(0))
        .unwrap()
}

fn replica_rows(conn: &Connection) -> Vec<(i64, String)> {
    let mut stmt = conn
        .prepare("SELECT id, content FROM replica_memories ORDER BY id")
        .unwrap();
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

#[test]
fn sync_delta_replays_from_durable_checkpoint_after_replica_apply_failure() {
    let source = Storage::open_in_memory().unwrap();
    let old_id = source
        .with_transaction(|conn| Ok(create_note(conn, "old replica content")?.id))
        .unwrap();
    let read_page = |cursor| {
        source
            .with_connection(|conn| get_sync_delta(conn, cursor))
            .unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replica.db");
    let mut replica = Connection::open(&path).unwrap();
    replica
        .execute_batch(
            "CREATE TABLE checkpoint (version INTEGER NOT NULL);
         INSERT INTO checkpoint VALUES (0);
         CREATE TABLE replica_memories (id INTEGER PRIMARY KEY, content TEXT NOT NULL);
         CREATE TABLE applied_effects (action TEXT NOT NULL);
         CREATE TRIGGER on_insert AFTER INSERT ON replica_memories BEGIN
           INSERT INTO applied_effects VALUES ('insert'); END;
         CREATE TRIGGER on_update AFTER UPDATE ON replica_memories BEGIN
           INSERT INTO applied_effects VALUES ('update'); END;
         CREATE TRIGGER on_delete AFTER DELETE ON replica_memories BEGIN
           INSERT INTO applied_effects VALUES ('delete'); END;",
        )
        .unwrap();
    apply_replica_page(&mut replica, &read_page(0)).unwrap();
    assert_eq!(replica_checkpoint(&replica), 1);

    let new_id = source.with_transaction(|conn| {
        conn.execute(
            "WITH RECURSIVE events(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM events WHERE n < 10000)
             INSERT INTO memory_events (event_type) SELECT 'synced' FROM events", [],
        )?;
        delete_memory(conn, old_id)?;
        Ok(create_note(conn, "new replica content")?.id)
    }).unwrap();

    let empty = read_page(replica_checkpoint(&replica));
    assert_eq!((empty.from_version, empty.to_version), (1, 10_001));
    assert!(empty.created.is_empty() && empty.updated.is_empty() && empty.deleted.is_empty());
    assert_eq!(
        replica_checkpoint(&replica),
        1,
        "reading does not confirm the page"
    );
    apply_replica_page(&mut replica, &empty).unwrap();
    assert_eq!(replica_checkpoint(&replica), 10_001);

    let page = read_page(replica_checkpoint(&replica));
    assert_eq!(page.deleted, [old_id]);
    assert_eq!(page.created[0].id, new_id);
    // Fail after writing both row effects but before saving the checkpoint.
    replica
        .execute_batch(
            "CREATE TEMP TRIGGER fail_checkpoint BEFORE UPDATE ON checkpoint BEGIN
           SELECT RAISE(ABORT, 'checkpoint write failed'); END;",
        )
        .unwrap();
    let error = apply_replica_page(&mut replica, &page).unwrap_err();
    assert!(error.to_string().contains("checkpoint write failed"));

    drop(replica);
    let mut replica = Connection::open(&path).unwrap();
    assert_eq!(replica_checkpoint(&replica), 10_001);
    assert_eq!(
        replica_rows(&replica),
        [(old_id, "old replica content".to_owned())]
    );
    let replay = read_page(replica_checkpoint(&replica));
    assert_eq!((replay.from_version, replay.to_version), (10_001, 10_003));
    apply_replica_page(&mut replica, &replay).unwrap();
    apply_replica_page(&mut replica, &page).unwrap(); // Lost confirmation; duplicate delivery.

    drop(replica);
    let replica = Connection::open(&path).unwrap();
    assert_eq!(replica_checkpoint(&replica), 10_003);
    assert_eq!(
        replica_rows(&replica),
        [(new_id, "new replica content".to_owned())]
    );
    let effects: String = replica.query_row(
        "SELECT group_concat(action, ',') FROM (SELECT action FROM applied_effects ORDER BY rowid)",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(effects, "insert,insert,delete");
    let caught_up = read_page(replica_checkpoint(&replica));
    assert_eq!(
        (caught_up.from_version, caught_up.to_version),
        (10_003, 10_003)
    );
    assert!(
        caught_up.created.is_empty()
            && caught_up.updated.is_empty()
            && caught_up.deleted.is_empty()
    );
}

#[test]
fn record_event_rejects_an_ignored_insert_instead_of_returning_a_stale_rowid() {
    let source = Storage::open_in_memory().unwrap();
    source
        .with_transaction(|conn| Ok(create_note(conn, "event before the ignored insert")?.id))
        .unwrap();
    source
        .with_connection(|conn| {
            let data = serde_json::json!({"action": "probe"});
            conn.execute_batch(
                "CREATE TEMP TRIGGER ignore_event BEFORE INSERT ON memory_events
                 BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            let ignored = record_event(conn, MemoryEventType::Synced, None, None, data.clone());
            assert!(
                matches!(&ignored, Err(EngramError::Storage(m)) if m.contains("not recorded")),
                "{ignored:?}"
            );
            conn.execute_batch("DROP TRIGGER ignore_event")?;
            let recorded = record_event(conn, MemoryEventType::Synced, None, None, data)?;
            let head: i64 =
                conn.query_row("SELECT MAX(id) FROM memory_events", [], |r| r.get(0))?;
            assert_eq!(recorded, head);
            Ok(())
        })
        .unwrap();
}
