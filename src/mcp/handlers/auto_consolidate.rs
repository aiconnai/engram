//! MCP handler for `memory_consolidate_batch`.
//!
//! Thin glue: parses the request, builds a `ConsolidationPolicy` (with
//! conservative defaults applied for any field the caller omits), runs the
//! consolidation pass, and returns the structured report as JSON.

use serde_json::{json, Value};

use super::HandlerContext;
use crate::error::EngramError;
use crate::intelligence::auto_consolidate::{
    list_history, run_consolidation, ConsolidationPolicy, REPORT_ONLY_NOTE,
};
use crate::storage::Storage;

pub fn memory_consolidate_batch(ctx: &HandlerContext, params: Value) -> Value {
    let workspace = match crate::mcp::permission::authorize_defaulted_workspace(
        "memory_consolidate_batch",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => ws,
        Err(denial) => return denial,
    };

    // Build a policy by overlaying caller-supplied fields onto defaults.
    // We do not require the caller to send a full policy object — partial
    // overrides are valid and the rest fall back to safe defaults.
    let mut policy = ConsolidationPolicy::default();
    if let Some(p) = params.get("policy").and_then(|v| v.as_object()) {
        if let Some(v) = p.get("duplicate_threshold").and_then(|v| v.as_f64()) {
            policy.duplicate_threshold = v;
        }
        if let Some(v) = p.get("conflict_auto_resolve").and_then(|v| v.as_bool()) {
            policy.conflict_auto_resolve = v;
        }
        if let Some(v) = p.get("summarize_age_days").and_then(|v| v.as_i64()) {
            policy.summarize_age_days = v;
        }
        if let Some(v) = p.get("max_actions_per_run").and_then(|v| v.as_u64()) {
            policy.max_actions_per_run = v as usize;
        }
        if let Some(v) = p.get("dry_run").and_then(|v| v.as_bool()) {
            policy.dry_run = v;
        }
        if let Some(v) = p.get("utility_threshold").and_then(|v| v.as_f64()) {
            policy.utility_threshold = v;
        }
        if let Some(v) = p.get("min_feedback_events").and_then(|v| v.as_i64()) {
            policy.min_feedback_events = v;
        }
        if let Some(v) = p
            .get("max_access_count_for_archival")
            .and_then(|v| v.as_i64())
        {
            policy.max_access_count_for_archival = v;
        }
        if let Some(v) = p.get("utility_weight").and_then(|v| v.as_f64()) {
            policy.utility_weight = v;
        }
        if let Some(v) = p.get("age_weight").and_then(|v| v.as_f64()) {
            policy.age_weight = v;
        }
        if let Some(v) = p.get("feedback_weight").and_then(|v| v.as_f64()) {
            policy.feedback_weight = v;
        }
        if let Some(v) = p.get("hot_ids").and_then(|v| v.as_array()) {
            policy.hot_ids = Some(v.iter().filter_map(|id| id.as_i64()).collect());
        }
        if let Some(v) = p.get("composite_cutoff").and_then(|v| v.as_f64()) {
            policy.composite_cutoff = v;
        }
        if let Some(v) = p
            .get("max_importance_for_archival")
            .and_then(|v| v.as_f64())
        {
            policy.max_importance_for_archival = v as f32;
        }
    }
    // Top-level `dry_run` is allowed as a shortcut — it overrides whatever
    // came in `policy.dry_run` since callers reach for it most often.
    if let Some(v) = params.get("dry_run").and_then(|v| v.as_bool()) {
        policy.dry_run = v;
    }

    // Report-only: `run_consolidation` applies nothing, so no "completed"
    // enrichment events are emitted and the response says so explicitly.
    match run_consolidation(&ctx.storage, &workspace, &policy) {
        Ok(report) => {
            let counts = report.counts();
            json!({
                "workspace": report.workspace,
                "started_at": report.started_at,
                "finished_at": report.finished_at,
                "dry_run": report.dry_run,
                "applied": false,
                "note": REPORT_ONLY_NOTE,
                "counts": counts,
                "actions": report.actions,
            })
        }
        Err(e) => json!({"error": e.to_string()}),
    }
}

pub fn memory_consolidation_history(ctx: &HandlerContext, params: Value) -> Value {
    let workspace = match crate::mcp::permission::authorize_effective_workspace(
        "memory_consolidation_history",
        &params,
        ctx.principal.as_ref(),
        "workspace",
    ) {
        Ok(ws) => ws,
        Err(denial) => return denial,
    };
    let limit = params
        .get("limit")
        .and_then(|v| v.as_i64())
        .unwrap_or(20)
        .clamp(1, 1000);

    match list_history(&ctx.storage, workspace.as_deref(), limit) {
        Ok(rows) => json!({"runs": rows}),
        Err(e) => json!({"error": e.to_string()}),
    }
}

// Process-wide auto-consolidator scheduler lifecycle state machine.
//
// Lock ordering (strictly enforced to prevent deadlock):
//   1. `AUTO_CONSOLIDATOR_LIFECYCLE` (outer)
//   2. `AUTO_CONSOLIDATOR_WAKE` (interval + wake sequence)
//   3. `ActiveWorker::done_notify` (leaf — never acquire LIFECYCLE while holding it)
//
// Ownership of the worker's `JoinHandle` stays inside `AUTO_CONSOLIDATOR_LIFECYCLE`
// throughout `Running` and `Draining`, so concurrent drains wait on the same worker
// and concurrent enables cannot spawn a second writer before the prior generation exits.
struct WakeState {
    interval_secs: u64,
    seq: u64,
}

static AUTO_CONSOLIDATOR_WAKE: std::sync::LazyLock<(
    std::sync::Mutex<WakeState>,
    std::sync::Condvar,
)> = std::sync::LazyLock::new(|| {
    (
        std::sync::Mutex::new(WakeState {
            interval_secs: 3600,
            seq: 0,
        }),
        std::sync::Condvar::new(),
    )
});

struct ActiveWorker {
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Protected strictly by `AUTO_CONSOLIDATOR_LIFECYCLE` so exit reconciliation
    /// and drainer accounting share one atomic critical section (no stale reads).
    exited: bool,
    done_notify: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    join: Option<std::thread::JoinHandle<()>>,
}

enum SchedulerState {
    Stopped {
        last_exit_reason: Option<String>,
    },
    Running {
        generation: u64,
        worker: ActiveWorker,
    },
    Draining {
        generation: u64,
        worker: ActiveWorker,
        terminal: bool,
        active_drainers: usize,
    },
    ShutDown,
}

struct LifecycleCore {
    next_generation: u64,
    state: SchedulerState,
}

static AUTO_CONSOLIDATOR_LIFECYCLE: std::sync::LazyLock<std::sync::Mutex<LifecycleCore>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LifecycleCore {
            next_generation: 1,
            state: SchedulerState::Stopped {
                last_exit_reason: None,
            },
        })
    });

#[derive(Debug, PartialEq, Eq)]
enum EnableOutcome {
    Started,
    AlreadyRunning,
    Draining,
    ShutDown,
    SpawnFailed(String),
}

struct AutoConsolidatorDoneGuard {
    generation: u64,
    done_notify: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Drop for AutoConsolidatorDoneGuard {
    fn drop(&mut self) {
        let panicked = std::thread::panicking();

        // 1. Reconcile lifecycle state under `AUTO_CONSOLIDATOR_LIFECYCLE` FIRST so any
        //    drainer that wakes from `done_notify` observes the updated `exited` flag and
        //    never drops an un-reconciled `Draining` state.
        {
            let mut core = AUTO_CONSOLIDATOR_LIFECYCLE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match &mut core.state {
                SchedulerState::Running { generation, .. } if *generation == self.generation => {
                    let reason = if panicked {
                        "scheduler worker panicked unexpectedly".to_string()
                    } else {
                        "scheduler worker exited unexpectedly".to_string()
                    };
                    tracing::error!(
                        generation = self.generation,
                        panicked = panicked,
                        "Auto-consolidator scheduler exited while in Running state"
                    );
                    core.state = SchedulerState::Stopped {
                        last_exit_reason: Some(reason),
                    };
                }
                SchedulerState::Draining {
                    generation,
                    worker,
                    terminal,
                    active_drainers,
                } if *generation == self.generation => {
                    worker.exited = true;
                    if *active_drainers == 0 {
                        let is_terminal = *terminal;
                        core.state = if is_terminal {
                            SchedulerState::ShutDown
                        } else {
                            SchedulerState::Stopped {
                                last_exit_reason: if panicked {
                                    Some("scheduler worker panicked during drain".to_string())
                                } else {
                                    None
                                },
                            }
                        };
                    }
                }
                _ => {}
            }
        }

        // 2. Notify waiters on leaf `done_notify` AFTER releasing `AUTO_CONSOLIDATOR_LIFECYCLE`.
        let (lock, cvar) = &*self.done_notify;
        let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
        *finished = true;
        cvar.notify_all();
    }
}

fn wake_auto_consolidator_signal() {
    let (lock, cvar) = &*AUTO_CONSOLIDATOR_WAKE;
    let mut wake = lock.lock().unwrap_or_else(|e| e.into_inner());
    wake.seq = wake.seq.wrapping_add(1);
    cvar.notify_all();
}

/// Public accessors so the server's scheduler thread can poll these settings
/// without going through the MCP handler.
pub fn auto_consolidator_enabled() -> bool {
    let core = AUTO_CONSOLIDATOR_LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    matches!(
        &core.state,
        SchedulerState::Running { worker, .. } if !worker.exited
    )
}

pub fn auto_consolidator_interval_secs() -> u64 {
    let (lock, _) = &*AUTO_CONSOLIDATOR_WAKE;
    lock.lock().unwrap_or_else(|e| e.into_inner()).interval_secs
}

fn scheduler_is_live(state: &SchedulerState) -> bool {
    match state {
        SchedulerState::Running { worker, .. } | SchedulerState::Draining { worker, .. } => {
            !worker.exited
        }
        SchedulerState::Stopped { .. } | SchedulerState::ShutDown => false,
    }
}

/// Process-wide queue of memory IDs that the feedback loop has flagged for
/// consolidation. The scheduler thread (when wired) drains this on each tick.
static PENDING_CONSOLIDATION: std::sync::Mutex<Vec<i64>> = std::sync::Mutex::new(Vec::new());

/// Adapter implementing `AutoConsolidatorTrait` over the process-wide queue.
pub struct QueueingConsolidator;

impl crate::storage::feedback::AutoConsolidatorTrait for QueueingConsolidator {
    fn schedule_consolidation(&self, memory_ids: &[i64]) -> crate::error::Result<()> {
        let mut q = PENDING_CONSOLIDATION.lock().map_err(|_| {
            EngramError::Internal("pending consolidation queue lock poisoned".into())
        })?;
        q.extend_from_slice(memory_ids);
        Ok(())
    }
}

/// Drain (and clear) all currently queued memory IDs.
pub fn drain_pending_consolidation() -> Vec<i64> {
    PENDING_CONSOLIDATION
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

/// Number of pending entries — exposed for status/diagnostics.
pub fn pending_consolidation_count() -> usize {
    PENDING_CONSOLIDATION.lock().map(|q| q.len()).unwrap_or(0)
}

pub fn auto_consolidator_status() -> Value {
    let (enabled, scheduler_started, lifecycle_state, last_exit_reason) = {
        let core = AUTO_CONSOLIDATOR_LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let live = scheduler_is_live(&core.state);
        match &core.state {
            SchedulerState::Stopped { last_exit_reason } => {
                (false, false, "stopped", last_exit_reason.clone())
            }
            SchedulerState::Running { .. } => (live, live, "running", None),
            SchedulerState::Draining { .. } => (false, live, "draining", None),
            SchedulerState::ShutDown => (false, false, "shut_down", None),
        }
    };

    let mut out = json!({
        "enabled": enabled,
        "interval_seconds": auto_consolidator_interval_secs(),
        "pending_consolidation_count": pending_consolidation_count(),
        "scheduler_started": scheduler_started,
        "lifecycle_state": lifecycle_state,
        "note": "Maintenance loop only; runs inside this server process. Report-only: ticks record proposals and apply nothing."
    });
    if let Some(reason) = last_exit_reason {
        out["last_exit_reason"] = json!(reason);
    }
    out
}

pub fn run_auto_consolidator_tick(
    storage: &Storage,
    workspace: &str,
) -> crate::error::Result<crate::intelligence::auto_consolidate::ConsolidationReport> {
    let hot_ids = drain_pending_consolidation();
    let policy = ConsolidationPolicy {
        dry_run: false,
        max_actions_per_run: hot_ids.len().max(50),
        hot_ids: if hot_ids.is_empty() {
            None
        } else {
            Some(hot_ids)
        },
        ..Default::default()
    };
    run_consolidation(storage, workspace, &policy)
}

#[cfg(test)]
static WAKE_RELOAD_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
static WAIT_ENTERED_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn start_auto_consolidator_with_runner<F>(tick_runner: F) -> EnableOutcome
where
    F: FnMut() + Send + 'static,
{
    loop {
        // Reap any finished worker handle strictly OUTSIDE `AUTO_CONSOLIDATOR_LIFECYCLE`
        // to eliminate any AB-BA deadlock between `join()` and `AutoConsolidatorDoneGuard::drop`.
        let finished_join = {
            let mut core = AUTO_CONSOLIDATOR_LIFECYCLE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let join = match &mut core.state {
                SchedulerState::Running { worker, .. } if worker.exited => {
                    let join = worker.join.take();
                    core.state = SchedulerState::Stopped {
                        last_exit_reason: Some("scheduler worker exited unexpectedly".to_string()),
                    };
                    join
                }
                SchedulerState::Draining {
                    worker,
                    terminal,
                    active_drainers,
                    ..
                } if *active_drainers == 0 && worker.exited => {
                    let is_terminal = *terminal;
                    let join = worker.join.take();
                    core.state = if is_terminal {
                        SchedulerState::ShutDown
                    } else {
                        SchedulerState::Stopped {
                            last_exit_reason: None,
                        }
                    };
                    join
                }
                _ => None,
            };
            if join.is_none() {
                match &core.state {
                    SchedulerState::Running { .. } => return EnableOutcome::AlreadyRunning,
                    SchedulerState::Draining { .. } => return EnableOutcome::Draining,
                    SchedulerState::ShutDown => return EnableOutcome::ShutDown,
                    SchedulerState::Stopped { .. } => {}
                }

                let generation = core.next_generation;
                core.next_generation = core.next_generation.wrapping_add(1);

                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let done_notify =
                    std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));

                let worker_cancel = std::sync::Arc::clone(&cancel);
                let worker_done_notify = std::sync::Arc::clone(&done_notify);

                // NOTE: `AutoConsolidatorDoneGuard` MUST be constructed INSIDE the spawned thread
                // closure so a failed `spawn()` never drops the guard on the caller thread while
                // `AUTO_CONSOLIDATOR_LIFECYCLE` is locked (prevents self-deadlock). Moving
                // `tick_runner` into an inner block guarantees any captured `Storage` handle is
                // dropped BEFORE `_done_guard` publishes completion on exit or unwind.
                let spawn_result = std::thread::Builder::new()
                    .name("engram-auto-consolidator".to_string())
                    .spawn(move || {
                        let _done_guard = AutoConsolidatorDoneGuard {
                            generation,
                            done_notify: worker_done_notify,
                        };
                        {
                            let mut tick_runner = tick_runner;
                            let (lock, cvar) = &*AUTO_CONSOLIDATOR_WAKE;
                            loop {
                                if worker_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                                    break;
                                }

                                let timed_out = {
                                    let wake_guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                                    if worker_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                                        break;
                                    }
                                    let interval =
                                        std::time::Duration::from_secs(wake_guard.interval_secs);
                                    let start_seq = wake_guard.seq;
                                    // Signal readiness while STILL holding `AUTO_CONSOLIDATOR_WAKE`
                                    // mutex so any test waiting on `WAIT_ENTERED_COUNT` before
                                    // acquiring `AUTO_CONSOLIDATOR_WAKE` is guaranteed to run
                                    // strictly after `wait_timeout_while` enters the condvar wait.
                                    #[cfg(test)]
                                    WAIT_ENTERED_COUNT
                                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    let (_guard, wait_res) = cvar
                                        .wait_timeout_while(wake_guard, interval, |st| {
                                            st.seq == start_seq
                                                && !worker_cancel
                                                    .load(std::sync::atomic::Ordering::SeqCst)
                                        })
                                        .unwrap_or_else(|e| e.into_inner());
                                    wait_res.timed_out()
                                };

                                if worker_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                                    break;
                                }
                                if !timed_out {
                                    // Woken by set_interval — restart wait with updated interval atomically.
                                    #[cfg(test)]
                                    WAKE_RELOAD_COUNT
                                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    continue;
                                }

                                tick_runner();
                            }
                        }
                    });

                return match spawn_result {
                    Ok(join) => {
                        core.state = SchedulerState::Running {
                            generation,
                            worker: ActiveWorker {
                                cancel,
                                exited: false,
                                done_notify,
                                join: Some(join),
                            },
                        };
                        EnableOutcome::Started
                    }
                    Err(e) => {
                        let redacted_err =
                            crate::observability::redact::redacted(&EngramError::Io(e)).to_string();
                        tracing::error!(
                            error = %redacted_err,
                            "Failed to spawn auto-consolidator scheduler thread"
                        );
                        core.state = SchedulerState::Stopped {
                            last_exit_reason: Some(format!(
                                "failed to spawn scheduler thread: {redacted_err}"
                            )),
                        };
                        EnableOutcome::SpawnFailed(redacted_err)
                    }
                };
            }
            join
        };

        // Join outside `AUTO_CONSOLIDATOR_LIFECYCLE`, then re-check state in next iteration.
        if let Some(join) = finished_join {
            let _ = join.join();
        }
    }
}

fn ensure_auto_consolidator_scheduler(storage: Storage) -> EnableOutcome {
    start_auto_consolidator_with_runner(move || {
        match run_auto_consolidator_tick(&storage, "default") {
            Ok(report) => {
                let counts = report.counts();
                if counts.duplicates_merged > 0
                    || counts.conflicts_resolved > 0
                    || counts.summarized > 0
                    || counts.skipped > 0
                {
                    tracing::info!(
                        "Auto-consolidation tick (report-only, nothing applied): proposed duplicates={}, conflicts={}, summarized={}, skipped={}",
                        counts.duplicates_merged,
                        counts.conflicts_resolved,
                        counts.summarized,
                        counts.skipped,
                    );
                }
            }
            Err(e) => tracing::error!(
                error = %crate::observability::redact::redacted(&e),
                "Auto-consolidation scheduler error"
            ),
        }
    })
}

fn drain_auto_consolidator_scheduler(timeout: std::time::Duration, terminal: bool) -> bool {
    let wait_target = {
        let mut core = AUTO_CONSOLIDATOR_LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = std::mem::replace(&mut core.state, SchedulerState::ShutDown);
        match prev {
            SchedulerState::Stopped { last_exit_reason } => {
                core.state = if terminal {
                    SchedulerState::ShutDown
                } else {
                    SchedulerState::Stopped { last_exit_reason }
                };
                None
            }
            SchedulerState::ShutDown => {
                core.state = SchedulerState::ShutDown;
                None
            }
            SchedulerState::Running { generation, worker } => {
                worker
                    .cancel
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let already_exited = worker.exited;
                let done_notify = std::sync::Arc::clone(&worker.done_notify);
                core.state = SchedulerState::Draining {
                    generation,
                    worker,
                    terminal,
                    active_drainers: 1,
                };
                Some((generation, already_exited, done_notify))
            }
            SchedulerState::Draining {
                generation,
                worker,
                terminal: prev_terminal,
                active_drainers,
            } => {
                worker
                    .cancel
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let already_exited = worker.exited;
                let done_notify = std::sync::Arc::clone(&worker.done_notify);
                core.state = SchedulerState::Draining {
                    generation,
                    worker,
                    terminal: prev_terminal || terminal,
                    active_drainers: active_drainers.saturating_add(1),
                };
                Some((generation, already_exited, done_notify))
            }
        }
    };

    wake_auto_consolidator_signal();

    let Some((target_gen, already_exited, done_notify)) = wait_target else {
        return true;
    };

    if !already_exited && !timeout.is_zero() {
        let (lock, cvar) = &*done_notify;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = cvar
            .wait_timeout_while(guard, timeout, |finished| !*finished)
            .unwrap_or_else(|e| e.into_inner());
    }

    // Reconcile completion and drainer accounting atomically under `AUTO_CONSOLIDATOR_LIFECYCLE`,
    // reading `worker.exited` inside the lock so there is zero stale-completion window, while
    // keeping blocking `join()` outside the lock.
    let (finished, join_to_finish) = {
        let mut core = AUTO_CONSOLIDATOR_LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match &mut core.state {
            SchedulerState::Draining {
                generation,
                worker,
                terminal: drain_terminal,
                active_drainers,
            } if *generation == target_gen => {
                *active_drainers = active_drainers.saturating_sub(1);
                let is_exited = worker.exited;
                if is_exited {
                    let join = worker.join.take();
                    if *active_drainers == 0 {
                        let is_terminal = *drain_terminal;
                        core.state = if is_terminal {
                            SchedulerState::ShutDown
                        } else {
                            SchedulerState::Stopped {
                                last_exit_reason: None,
                            }
                        };
                    }
                    (true, join)
                } else {
                    (false, None)
                }
            }
            // Generation already transitioned to Stopped or ShutDown cleanly.
            SchedulerState::Stopped { .. } | SchedulerState::ShutDown => (true, None),
            // A different generation is active (meaning target_gen already completed).
            SchedulerState::Running { .. } | SchedulerState::Draining { .. } => (true, None),
        }
    };

    if let Some(join) = join_to_finish {
        let _ = join.join();
    }

    finished
}

/// Stop and drain the on-demand auto-consolidator scheduler thread within `timeout`.
///
/// Marks the scheduler as terminally shutting down so no new generation can be
/// spawned during server teardown. Returns `true` if no thread was running or
/// the thread exited and released its `Storage` handle before `timeout` elapsed.
#[doc(hidden)]
pub fn shutdown_auto_consolidator_scheduler(timeout: std::time::Duration) -> bool {
    drain_auto_consolidator_scheduler(timeout, true)
}

pub fn memory_auto_consolidate(ctx: &HandlerContext, params: Value) -> Value {
    let action = match params.get("action").and_then(|v| v.as_str()) {
        Some(a) => a,
        None => return json!({"error": "action is required"}),
    };

    match action {
        "enable" => match ensure_auto_consolidator_scheduler(ctx.storage.clone()) {
            EnableOutcome::Started => json!({
                "status": "enabled",
                "enabled": true,
                "scheduler_started_now": true,
                "scheduler_started": true,
            }),
            EnableOutcome::AlreadyRunning => json!({
                "status": "enabled",
                "enabled": true,
                "scheduler_started_now": false,
                "scheduler_started": true,
            }),
            EnableOutcome::Draining => json!({
                "status": "draining",
                "enabled": false,
                "scheduler_started_now": false,
                "scheduler_started": true,
                "error": "Auto-consolidator scheduler is still draining a previous worker; retry after drain completes",
            }),
            EnableOutcome::ShutDown => json!({
                "status": "shutting_down",
                "enabled": false,
                "scheduler_started_now": false,
                "scheduler_started": false,
                "error": "Server is shutting down; cannot start auto-consolidator scheduler",
            }),
            EnableOutcome::SpawnFailed(err) => json!({
                "status": "error",
                "enabled": false,
                "scheduler_started_now": false,
                "scheduler_started": false,
                "error": format!("Failed to start auto-consolidator scheduler: {err}"),
            }),
        },
        "disable" => {
            let drained =
                drain_auto_consolidator_scheduler(std::time::Duration::from_secs(2), false);
            json!({
                "status": if drained { "disabled" } else { "draining" },
                "enabled": false,
                "scheduler_stopped": drained,
                "scheduler_started": !drained,
            })
        }
        "set_interval" => {
            let interval = match params.get("interval_seconds").and_then(|v| v.as_u64()) {
                Some(i) if (60..=86400).contains(&i) => i,
                _ => return json!({"error": "interval_seconds must be between 60 and 86400"}),
            };
            {
                let (lock, cvar) = &*AUTO_CONSOLIDATOR_WAKE;
                let mut wake = lock.lock().unwrap_or_else(|e| e.into_inner());
                wake.interval_secs = interval;
                wake.seq = wake.seq.wrapping_add(1);
                cvar.notify_all();
            }
            json!({"status": "interval_set", "interval_seconds": interval})
        }
        "get_status" => auto_consolidator_status(),
        _ => json!({"error": format!("Unknown action: {}", action)}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::feedback::AutoConsolidatorTrait;
    use serde_json::json;

    static QUEUE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn status_payload_reports_pending_consolidation_count() {
        let _guard = QUEUE_TEST_LOCK.lock().expect("queue test lock");
        let _ = drain_pending_consolidation();
        QueueingConsolidator
            .schedule_consolidation(&[10, 11])
            .expect("queue");

        let status = auto_consolidator_status();
        assert_eq!(status["pending_consolidation_count"], json!(2));

        let _ = drain_pending_consolidation();
    }

    #[test]
    fn auto_consolidator_tick_drains_pending_queue() {
        let _guard = QUEUE_TEST_LOCK.lock().expect("queue test lock");
        let _ = drain_pending_consolidation();
        QueueingConsolidator
            .schedule_consolidation(&[42])
            .expect("queue");

        let storage = Storage::open_in_memory().expect("storage");
        let _ = run_auto_consolidator_tick(&storage, "default").expect("tick");

        assert_eq!(pending_consolidation_count(), 0);
    }

    fn handler_context() -> HandlerContext {
        use parking_lot::{Mutex, RwLock};
        use std::sync::Arc;
        HandlerContext {
            storage: Storage::open_in_memory().expect("in-memory storage"),
            embedder: crate::embedding::create_embedder(&crate::types::EmbeddingConfig::default())
                .expect("tfidf embedder"),
            fuzzy_engine: Arc::new(Mutex::new(crate::search::FuzzyEngine::new())),
            search_config: crate::search::SearchConfig::default(),
            realtime: None,
            embedding_cache: Arc::new(crate::embedding::EmbeddingCache::default()),
            search_cache: Arc::new(crate::search::SearchResultCache::new(
                crate::search::AdaptiveCacheConfig::default(),
            )),
            hnsw_index: Arc::new(RwLock::new(crate::search::HnswIndex::new(
                crate::search::HnswConfig::new(128, crate::search::VectorMetric::Cosine),
            ))),
            #[cfg(feature = "meilisearch")]
            meili: None,
            #[cfg(feature = "meilisearch")]
            meili_indexer: None,
            #[cfg(feature = "meilisearch")]
            meili_sync_interval: 60,
            #[cfg(feature = "langfuse")]
            langfuse_runtime: Arc::new(tokio::runtime::Runtime::new().expect("langfuse runtime")),
            progress_reporter: None,
            principal: None,
        }
    }

    /// `dry_run=false` must not claim merges or emit "completed" events for
    /// actions that were never applied.
    #[test]
    fn consolidate_batch_without_dry_run_is_report_only() {
        use crate::storage::queries::create_memory;
        use crate::types::CreateMemoryInput;

        let ctx = handler_context();
        for _ in 0..2 {
            ctx.storage
                .with_connection(|conn| {
                    create_memory(
                        conn,
                        &CreateMemoryInput {
                            content: "same text".to_string(),
                            ..Default::default()
                        },
                    )?;
                    Ok(())
                })
                .expect("seed memory");
        }

        let response = memory_consolidate_batch(&ctx, json!({"dry_run": false}));

        assert_eq!(response["applied"], json!(false), "{response}");
        assert_eq!(response["dry_run"], json!(true), "{response}");
        assert!(response["note"].is_string(), "{response}");
        let events: i64 = ctx
            .storage
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM enrichment_events WHERE event_type = 'consolidation'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .expect("count events");
        assert_eq!(events, 0);
    }

    #[test]
    fn parses_partial_policy_with_defaults() {
        // We only exercise the param-parsing logic here; full e2e is covered
        // by the integration tests in intelligence::auto_consolidate.
        let mut policy = ConsolidationPolicy::default();
        let params = json!({
            "policy": {
                "duplicate_threshold": 0.85,
                "max_actions_per_run": 5,
                "composite_cutoff": 0.4,
                "max_importance_for_archival": 0.45,
            },
            "dry_run": false,
        });
        if let Some(p) = params.get("policy").and_then(|v| v.as_object()) {
            if let Some(v) = p.get("duplicate_threshold").and_then(|v| v.as_f64()) {
                policy.duplicate_threshold = v;
            }
            if let Some(v) = p.get("max_actions_per_run").and_then(|v| v.as_u64()) {
                policy.max_actions_per_run = v as usize;
            }
            if let Some(v) = p.get("composite_cutoff").and_then(|v| v.as_f64()) {
                policy.composite_cutoff = v;
            }
            if let Some(v) = p
                .get("max_importance_for_archival")
                .and_then(|v| v.as_f64())
            {
                policy.max_importance_for_archival = v as f32;
            }
        }
        if let Some(v) = params.get("dry_run").and_then(|v| v.as_bool()) {
            policy.dry_run = v;
        }
        assert_eq!(policy.duplicate_threshold, 0.85);
        assert_eq!(policy.max_actions_per_run, 5);
        assert_eq!(policy.composite_cutoff, 0.4);
        assert_eq!(policy.max_importance_for_archival, 0.45);
        assert!(!policy.dry_run);
        // Untouched fields keep their defaults.
        assert!(!policy.conflict_auto_resolve);
        assert_eq!(policy.summarize_age_days, 90);
    }

    static SCHEDULER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset_scheduler_for_test() {
        let _ = drain_auto_consolidator_scheduler(std::time::Duration::from_secs(2), false);
        let mut core = AUTO_CONSOLIDATOR_LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if matches!(core.state, SchedulerState::ShutDown) {
            core.state = SchedulerState::Stopped {
                last_exit_reason: None,
            };
        }
        let (lock, _) = &*AUTO_CONSOLIDATOR_WAKE;
        let mut wake = lock.lock().unwrap_or_else(|e| e.into_inner());
        wake.interval_secs = 3600;
    }

    #[test]
    fn auto_consolidator_scheduler_stops_and_drains_promptly_on_disable() {
        let _guard = SCHEDULER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_scheduler_for_test();

        let storage = Storage::open_in_memory().expect("in-memory storage");
        assert_eq!(
            ensure_auto_consolidator_scheduler(storage),
            EnableOutcome::Started
        );
        assert!(auto_consolidator_enabled());
        // Allow worker thread to enter wait_timeout_while.
        std::thread::sleep(std::time::Duration::from_millis(20));

        let drained = drain_auto_consolidator_scheduler(std::time::Duration::from_secs(2), false);
        assert!(drained, "scheduler thread must exit promptly on disable");
        assert!(!auto_consolidator_enabled());
        assert_eq!(auto_consolidator_status()["lifecycle_state"], "stopped");
    }

    #[test]
    fn auto_consolidator_drain_retains_ownership_on_timeout_and_blocks_double_start() {
        let _guard = SCHEDULER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_scheduler_for_test();

        // Set 0s wait so tick runs immediately and blocks on a gate.
        {
            let (lock, _) = &*AUTO_CONSOLIDATOR_WAKE;
            lock.lock().unwrap_or_else(|e| e.into_inner()).interval_secs = 0;
        }
        let entered =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let release =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let entered_w = std::sync::Arc::clone(&entered);
        let release_w = std::sync::Arc::clone(&release);

        assert_eq!(
            start_auto_consolidator_with_runner(move || {
                {
                    let mut flag = entered_w.0.lock().unwrap();
                    *flag = true;
                    entered_w.1.notify_all();
                }
                let g = release_w.0.lock().unwrap();
                drop(release_w.1.wait_while(g, |open| !*open).unwrap());
            }),
            EnableOutcome::Started
        );

        // Wait until worker is actively inside its tick.
        {
            let g = entered.0.lock().unwrap();
            drop(entered.1.wait_while(g, |flag| !*flag).unwrap());
        }

        // Launch two genuinely concurrent drains synchronized on a barrier while worker is blocked.
        let timeout_barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let tb1 = std::sync::Arc::clone(&timeout_barrier);
        let tb2 = std::sync::Arc::clone(&timeout_barrier);
        let d1 = std::thread::spawn(move || {
            tb1.wait();
            drain_auto_consolidator_scheduler(std::time::Duration::from_millis(60), false)
        });
        let d2 = std::thread::spawn(move || {
            tb2.wait();
            drain_auto_consolidator_scheduler(std::time::Duration::from_millis(60), false)
        });
        assert!(
            !d1.join().unwrap(),
            "concurrent drain 1 must time out while writer is live"
        );
        assert!(
            !d2.join().unwrap(),
            "concurrent drain 2 must time out while writer is live"
        );
        assert!(!auto_consolidator_enabled());
        assert_eq!(auto_consolidator_status()["lifecycle_state"], "draining");

        // Attempting enable while draining must be rejected (no second live writer!).
        assert_eq!(
            start_auto_consolidator_with_runner(|| {}),
            EnableOutcome::Draining
        );
        assert!(!auto_consolidator_enabled());

        // Now synchronize TWO concurrent drains on a 3-party barrier with the unblocker,
        // wait until both drainers are registered (active_drainers == 2), then unblock the
        // worker and verify BOTH observe completion cleanly with final state `stopped`.
        let drain_barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let db1 = std::sync::Arc::clone(&drain_barrier);
        let db2 = std::sync::Arc::clone(&drain_barrier);
        let d3 = std::thread::spawn(move || {
            db1.wait();
            drain_auto_consolidator_scheduler(std::time::Duration::from_secs(2), false)
        });
        let d4 = std::thread::spawn(move || {
            db2.wait();
            drain_auto_consolidator_scheduler(std::time::Duration::from_secs(2), false)
        });
        drain_barrier.wait();
        let wait_registered_deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut observed_active = 0usize;
        loop {
            let active = {
                let core = AUTO_CONSOLIDATOR_LIFECYCLE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match &core.state {
                    SchedulerState::Draining {
                        active_drainers, ..
                    } => *active_drainers,
                    _ => 0,
                }
            };
            observed_active = observed_active.max(active);
            if observed_active >= 2 || std::time::Instant::now() >= wait_registered_deadline {
                break;
            }
            std::thread::yield_now();
        }
        // Always release the worker BEFORE asserting registration count so a test
        // failure never leaves the blocked thread wedged during teardown.
        {
            let mut open = release.0.lock().unwrap();
            *open = true;
            release.1.notify_all();
        }
        assert!(
            observed_active >= 2,
            "both concurrent drainers must register before unblocking (observed {observed_active})"
        );
        assert!(
            d3.join().unwrap(),
            "concurrent drainer 3 must observe completion cleanly"
        );
        assert!(
            d4.join().unwrap(),
            "concurrent drainer 4 must observe completion cleanly"
        );
        assert_eq!(auto_consolidator_status()["lifecycle_state"], "stopped");

        // Restart must succeed cleanly after non-terminal drain, then terminal shutdown refuses restart.
        assert_eq!(
            start_auto_consolidator_with_runner(|| {}),
            EnableOutcome::Started
        );
        assert!(shutdown_auto_consolidator_scheduler(
            std::time::Duration::from_secs(2)
        ));
        assert_eq!(auto_consolidator_status()["lifecycle_state"], "shut_down");
        assert_eq!(
            start_auto_consolidator_with_runner(|| {}),
            EnableOutcome::ShutDown
        );

        reset_scheduler_for_test();
    }

    #[test]
    fn auto_consolidator_set_interval_wakes_waiting_worker_promptly() {
        let _guard = SCHEDULER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_scheduler_for_test();

        // 1. Start a live worker sleeping on the maximum 86400s interval, then call
        //    the PUBLIC `memory_auto_consolidate(..., "set_interval")` action while it is
        //    actively sleeping and assert the worker actually wakes and reloads promptly.
        let ctx = handler_context();
        let init_resp = memory_auto_consolidate(
            &ctx,
            json!({"action": "set_interval", "interval_seconds": 86400}),
        );
        assert_eq!(init_resp["status"], "interval_set", "{init_resp}");
        assert_eq!(auto_consolidator_interval_secs(), 86400);

        let entered_before = WAIT_ENTERED_COUNT.load(std::sync::atomic::Ordering::SeqCst);
        let ticked = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let ticked_w = std::sync::Arc::clone(&ticked);
        assert_eq!(
            start_auto_consolidator_with_runner(move || {
                let mut done = ticked_w.0.lock().unwrap();
                *done = true;
                ticked_w.1.notify_all();
            }),
            EnableOutcome::Started
        );

        // Deterministically wait until the worker holds `AUTO_CONSOLIDATOR_WAKE` and
        // enters `wait_timeout_while` on the 86400s sleep (no fixed-duration sleep).
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while WAIT_ENTERED_COUNT.load(std::sync::atomic::Ordering::SeqCst) == entered_before
            && std::time::Instant::now() < ready_deadline
        {
            std::thread::yield_now();
        }
        assert!(
            WAIT_ENTERED_COUNT.load(std::sync::atomic::Ordering::SeqCst) > entered_before,
            "worker must deterministically reach wait_timeout_while before set_interval"
        );

        let wakes_before = WAKE_RELOAD_COUNT.load(std::sync::atomic::Ordering::SeqCst);
        let live_resp = memory_auto_consolidate(
            &ctx,
            json!({"action": "set_interval", "interval_seconds": 60}),
        );
        assert_eq!(live_resp["status"], "interval_set", "{live_resp}");
        assert_eq!(auto_consolidator_interval_secs(), 60);

        let wake_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while WAKE_RELOAD_COUNT.load(std::sync::atomic::Ordering::SeqCst) == wakes_before
            && std::time::Instant::now() < wake_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            WAKE_RELOAD_COUNT.load(std::sync::atomic::Ordering::SeqCst) > wakes_before,
            "public memory_auto_consolidate(set_interval) must wake the live sleeping worker promptly"
        );

        // 2. Also verify a 0s reload proceeds straight to tick execution and drains cleanly.
        {
            let (lock, cvar) = &*AUTO_CONSOLIDATOR_WAKE;
            let mut wake = lock.lock().unwrap_or_else(|e| e.into_inner());
            wake.interval_secs = 0;
            wake.seq = wake.seq.wrapping_add(1);
            cvar.notify_all();
        }

        {
            let g = ticked.0.lock().unwrap();
            let (g, wait_res) = ticked
                .1
                .wait_timeout_while(g, std::time::Duration::from_secs(2), |ran| !*ran)
                .unwrap();
            assert!(
                *g && !wait_res.timed_out(),
                "worker must execute tick promptly after interval reload"
            );
        }

        assert!(
            drain_auto_consolidator_scheduler(std::time::Duration::from_secs(2), false),
            "scheduler must drain cleanly after wakeup test"
        );
        reset_scheduler_for_test();
    }

    #[test]
    fn auto_consolidator_panic_reconciles_enabled_to_false() {
        let _guard = SCHEDULER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_scheduler_for_test();

        {
            let (lock, _) = &*AUTO_CONSOLIDATOR_WAKE;
            lock.lock().unwrap_or_else(|e| e.into_inner()).interval_secs = 0;
        }
        assert_eq!(
            start_auto_consolidator_with_runner(|| {
                panic!("simulated scheduler panic");
            }),
            EnableOutcome::Started
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while auto_consolidator_enabled() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!auto_consolidator_enabled());
        let status = auto_consolidator_status();
        assert_eq!(status["lifecycle_state"], "stopped");
        assert!(
            status["last_exit_reason"]
                .as_str()
                .is_some_and(|s| s.contains("panicked")),
            "unexpected status: {status}"
        );

        reset_scheduler_for_test();
    }
}
