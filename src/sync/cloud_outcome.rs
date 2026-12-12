//! Local observations of tracked transfers, in the existing sync task table.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use super::SyncDirection;
use crate::error::{EngramError, Result};

/// What the cloud worker reported about the transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTransferObservation {
    /// The transfer path returned success at the time of the attempt.
    ReportedSuccess,
    /// The transfer path returned an error. The destination may have changed.
    SuccessNotReported,
}

/// Whether the final aggregate `sync_state` update succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncBookkeepingObservation {
    Updated,
    UpdateFailed,
}

/// A local observation of a finished tracked attempt, not a trusted receipt.
/// Transfer and aggregate bookkeeping can have different outcomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedSyncOutcome {
    pub id: Uuid,
    pub direction: SyncDirection,
    pub transfer: SyncTransferObservation,
    pub bookkeeping: SyncBookkeepingObservation,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
}

fn task_id(id: Uuid) -> String {
    format!("cloud-sync:{id}")
}

/// Read the worker's terminal observation from the supplied SQLite database.
///
/// `None` means no observation is available here. It does not distinguish an
/// unknown ID, an accepted but unfinished or interrupted attempt, or a failed
/// local record write. A database/record error likewise does not tell whether
/// the transfer occurred. Reconcile uncertain transfers before repeating.
///
/// Older backups and copies can omit or contain observations. A record is not
/// an idempotency key or proof of the present state of the other copy. The
/// byte count and raw errors are available only from the in-process ticket.
pub fn get_sync_outcome(conn: &Connection, id: Uuid) -> Result<Option<RecordedSyncOutcome>> {
    let row = conn
        .query_row(
            "SELECT task_type, status, started_at, completed_at
             FROM sync_tasks WHERE task_id = ?1",
            [task_id(id)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((task_type, status, started_at, completed_at)) = row else {
        return Ok(None);
    };
    let direction = match task_type.as_str() {
        "cloud_push" => SyncDirection::Push,
        "cloud_pull" => SyncDirection::Pull,
        _ => return Err(invalid_record()),
    };
    let (transfer, bookkeeping) = status.split_once('/').ok_or_else(invalid_record)?;
    let transfer = match transfer {
        "reported_success" => SyncTransferObservation::ReportedSuccess,
        "success_not_reported" => SyncTransferObservation::SuccessNotReported,
        _ => return Err(invalid_record()),
    };
    let bookkeeping = match bookkeeping {
        "updated" => SyncBookkeepingObservation::Updated,
        "update_failed" => SyncBookkeepingObservation::UpdateFailed,
        _ => return Err(invalid_record()),
    };
    Ok(Some(RecordedSyncOutcome {
        id,
        direction,
        transfer,
        bookkeeping,
        started_at: parse_timestamp(&started_at)?,
        completed_at: parse_timestamp(completed_at.as_deref().ok_or_else(invalid_record)?)?,
    }))
}

fn invalid_record() -> EngramError {
    EngramError::Storage("invalid tracked cloud sync outcome".into())
}

fn parse_timestamp(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|_| invalid_record())
}

pub(super) fn record_sync_outcome(conn: &Connection, outcome: &RecordedSyncOutcome) -> Result<()> {
    if !conn.is_autocommit() {
        return Err(EngramError::Storage(
            "tracked cloud sync outcome requires an independent SQLite write".into(),
        ));
    }
    let task_type = match outcome.direction {
        SyncDirection::Push => "cloud_push",
        SyncDirection::Pull => "cloud_pull",
        SyncDirection::Bidirectional => return Err(invalid_record()),
    };
    let transfer = match outcome.transfer {
        SyncTransferObservation::ReportedSuccess => "reported_success",
        SyncTransferObservation::SuccessNotReported => "success_not_reported",
    };
    let bookkeeping = match outcome.bookkeeping {
        SyncBookkeepingObservation::Updated => "updated",
        SyncBookkeepingObservation::UpdateFailed => "update_failed",
    };
    // No upsert or reuse of Langfuse counters / error_message. The ID is
    // allocated by the ticket, not supplied by a cloud endpoint or a caller.
    let inserted = conn.execute(
        "INSERT INTO sync_tasks (task_id, task_type, status, started_at, completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            task_id(outcome.id),
            task_type,
            format!("{transfer}/{bookkeeping}"),
            outcome.started_at.to_rfc3339(),
            outcome.completed_at.to_rfc3339(),
        ],
    )?;
    if inserted != 1 {
        return Err(EngramError::Storage(
            "tracked cloud sync outcome was not written".into(),
        ));
    }
    Ok(())
}
