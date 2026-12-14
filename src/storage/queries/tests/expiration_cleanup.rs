use super::*;

#[test]
fn test_set_memory_expiration() {
    let storage = Storage::open_in_memory().unwrap();

    storage
        .with_transaction(|conn| {
            // Create a permanent memory
            let memory = create_memory(
                conn,
                &CreateMemoryInput {
                    content: "Initially permanent".to_string(),
                    memory_type: MemoryType::Note,
                    tags: vec![],
                    metadata: HashMap::new(),
                    importance: None,
                    scope: Default::default(),
                    workspace: None,
                    tier: Default::default(),
                    defer_embedding: true,
                    ttl_seconds: None,
                    dedup_mode: Default::default(),
                    dedup_threshold: None,
                    event_time: None,
                    event_duration_seconds: None,
                    trigger_pattern: None,
                    summary_of_id: None,
                    media_url: None,
                },
            )?;

            assert!(memory.expires_at.is_none());

            // Set expiration to 30 minutes
            let updated = set_memory_expiration(conn, memory.id, Some(1800))?;
            assert!(updated.expires_at.is_some());

            // Remove expiration (make permanent again) - use Some(0) to clear
            let permanent_again = set_memory_expiration(conn, memory.id, Some(0))?;
            assert!(permanent_again.expires_at.is_none());

            Ok(())
        })
        .unwrap();
}

#[test]
fn test_cleanup_expired_memories() {
    let storage = Storage::open_in_memory().unwrap();

    storage
        .with_transaction(|conn| {
            // Create 3 daily memories that we'll expire manually
            let mut expired_ids = vec![];
            for i in 0..3 {
                let mem = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: format!("To expire {}", i),
                        memory_type: MemoryType::Note,
                        tags: vec![],
                        metadata: HashMap::new(),
                        importance: None,
                        scope: Default::default(),
                        workspace: None,
                        tier: MemoryTier::Daily, // Daily tier for expiring memories
                        defer_embedding: true,
                        ttl_seconds: Some(3600), // 1 hour TTL
                        dedup_mode: Default::default(),
                        dedup_threshold: None,
                        event_time: None,
                        event_duration_seconds: None,
                        trigger_pattern: None,
                        summary_of_id: None,
                        media_url: None,
                    },
                )?;
                expired_ids.push(mem.id);
            }

            // Create 2 active memories (permanent)
            for i in 0..2 {
                create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: format!("Active {}", i),
                        memory_type: MemoryType::Note,
                        tags: vec![],
                        metadata: HashMap::new(),
                        importance: None,
                        scope: Default::default(),
                        workspace: None,
                        tier: Default::default(),
                        defer_embedding: true,
                        ttl_seconds: None,
                        dedup_mode: Default::default(),
                        dedup_threshold: None,
                        event_time: None,
                        event_duration_seconds: None,
                        trigger_pattern: None,
                        summary_of_id: None,
                        media_url: None,
                    },
                )?;
            }

            // All 5 should be visible initially
            let results = list_memories(conn, &ListOptions::default())?;
            assert_eq!(results.len(), 5);

            // Manually expire the first 3 memories
            let past = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
            for id in &expired_ids {
                conn.execute(
                    "UPDATE memories SET expires_at = ? WHERE id = ?",
                    params![past, id],
                )?;
            }

            // Count expired
            let expired_count = count_expired_memories(conn)?;
            assert_eq!(expired_count, 3);

            let before = get_sync_version(conn)?.version;
            // Cleanup should delete 3
            let deleted = cleanup_expired_memories(conn)?;
            assert_eq!(deleted, 3);

            let mut delta = get_sync_delta(conn, before)?;
            delta.deleted.sort_unstable();
            assert_eq!(delta.deleted, expired_ids);
            assert_eq!(delta.to_version, before + deleted);
            assert_eq!(cleanup_expired_memories(conn)?, 0);
            assert_eq!(get_sync_version(conn)?.version, delta.to_version);

            // Verify only 2 remain
            let remaining = list_memories(conn, &ListOptions::default())?;
            assert_eq!(remaining.len(), 2);

            // No more expired
            let expired_count = count_expired_memories(conn)?;
            assert_eq!(expired_count, 0);

            Ok(())
        })
        .unwrap();
}

#[test]
fn expiry_cleanup_rolls_back_the_whole_batch_on_event_failure() {
    let storage = Storage::open_in_memory().unwrap();
    storage
        .with_connection(|conn| {
            for i in 0..2 {
                let memory = create_memory(
                    conn,
                    &CreateMemoryInput {
                        content: format!("expiry probe {i}"),
                        tags: vec!["keep-on-failure".into()],
                        tier: MemoryTier::Daily,
                        ..Default::default()
                    },
                )?;
                conn.execute(
                    "UPDATE memories SET expires_at = '2000-01-01T00:00:00Z' WHERE id = ?",
                    [memory.id],
                )?;
            }
            let before = get_sync_version(conn)?.version;
            conn.execute_batch(
                "CREATE TRIGGER fail_cleanup BEFORE INSERT ON memory_events
                 WHEN NEW.event_type = 'deleted' AND
                   (NEW.memory_id IS NULL OR NEW.memory_id = (SELECT MAX(id) FROM memories))
                 BEGIN SELECT RAISE(ABORT, 'cannot record last tombstone'); END;",
            )?;
            assert!(cleanup_expired_memories(conn).is_err());
            assert_eq!(count_expired_memories(conn)?, 2);
            let tags: i64 = conn.query_row("SELECT count(*) FROM memory_tags", [], |r| r.get(0))?;
            assert_eq!(tags, 2);
            assert_eq!(get_sync_version(conn)?.version, before);
            conn.execute_batch(
                "DROP TRIGGER fail_cleanup;
                 CREATE TRIGGER skip_sync_update BEFORE UPDATE ON sync_state
                 BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            assert!(cleanup_expired_memories(conn).is_err());
            assert_eq!(count_expired_memories(conn)?, 2);
            assert_eq!(get_sync_version(conn)?.version, before);
            conn.execute_batch("DROP TRIGGER skip_sync_update")?;
            assert_eq!(cleanup_expired_memories(conn)?, 2);
            assert_eq!(get_sync_delta(conn, before)?.deleted.len(), 2);
            Ok(())
        })
        .unwrap();
}
