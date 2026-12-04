//! Engram Watcher Daemon
//!
//! Monitors file system changes, browser history, and application focus events,
//! then stores observations as Engram memories via the MCP HTTP API (`/v1/mcp`).
//!
//! # Delivery & Backpressure Contract
//!
//! - Events are dispatched using the canonical MCP `tools/call` (`memory_create`)
//!   envelope and confirmed only when HTTP 200 carries a matching JSON-RPC `id`,
//!   no JSON-RPC `error`, `result.isError != true`, and a created memory `id > 0`.
//! - Delivery remains best-effort: producers enqueue without blocking onto a
//!   bounded queue (`DEFAULT_QUEUE_CAPACITY` items and `DEFAULT_MAX_QUEUE_BYTES`
//!   UTF-8 payload bytes). Overflow drops are counted and rate-limit logged.
//!
//! # Usage
//!
//! ```bash
//! # Run with default config (~/.config/engram/watcher.toml)
//! engram-watcher
//!
//! # Run with custom config path
//! engram-watcher --config /path/to/watcher.toml
//!
//! # Dry-run: print events without sending to Engram
//! engram-watcher --dry-run
//!
//! # Enable verbose tracing output
//! engram-watcher --verbose
//! ```

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc as stdmpsc, Arc};
use std::time::Duration;

use chrono::Utc;
use clap::Parser;
use serde_json::Value;
use tracing::{debug, error, info, warn};

use engram::mcp::protocol::{methods, McpResponse, ToolCallResult, ToolContent};
use engram::observability::redact::{opaque, path_label};
use engram::watcher::{
    app_focus::AppFocusWatcher,
    browser::BrowserWatcher,
    config::WatcherConfig,
    fs_watcher::{FileEvent, FsWatcher},
};

/// Default upper bound on queued watcher events waiting for HTTP delivery.
const DEFAULT_QUEUE_CAPACITY: usize = 1024;
/// Default upper bound on total in-queue UTF-8 payload bytes (`16 MiB`).
const DEFAULT_MAX_QUEUE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum MCP HTTP response payload accepted from the server (`1 MiB`).
const MAX_MCP_RESPONSE_BYTES: usize = 1024 * 1024;
/// Best-effort drain window on daemon shutdown before aborting in-flight work.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// CLI arguments
// ---------------------------------------------------------------------------

/// Engram Watcher Daemon — monitors files, browser history, and app focus,
/// then stores observations as Engram memories.
#[derive(Parser, Debug)]
#[command(name = "engram-watcher")]
#[command(about = "Engram watcher daemon: file, browser, and app-focus monitoring")]
#[command(version)]
struct Args {
    /// Path to the watcher TOML configuration file.
    ///
    /// Defaults to `~/.config/engram/watcher.toml` when not provided.
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Print events without sending them to the Engram server.
    ///
    /// Useful for testing the configuration without side effects.
    #[arg(long, default_value = "false")]
    dry_run: bool,

    /// Enable verbose tracing output (sets RUST_LOG=debug if not already set).
    #[arg(short, long, default_value = "false")]
    verbose: bool,
}

// ---------------------------------------------------------------------------
// Bounded event queue + metrics
// ---------------------------------------------------------------------------

/// Observable counters for queue backpressure and MCP delivery outcomes.
#[derive(Debug, Default)]
struct WatcherMetrics {
    queued_bytes: AtomicUsize,
    enqueued_total: AtomicU64,
    dropped_queue_full: AtomicU64,
    dropped_byte_budget: AtomicU64,
    sent_ok: AtomicU64,
    send_failed: AtomicU64,
}

impl WatcherMetrics {
    fn should_log_drop(drop_count: u64) -> bool {
        drop_count.is_power_of_two()
    }
}

/// Event held in the bounded channel. Releases its byte reservation on drop so
/// consumer aborts or channel closures never leak `queued_bytes`.
struct QueuedEvent {
    content: String,
    memory_type: &'static str,
    tags: Vec<String>,
    reserved_bytes: usize,
    metrics: Arc<WatcherMetrics>,
}

impl Drop for QueuedEvent {
    fn drop(&mut self) {
        self.metrics
            .queued_bytes
            .fetch_sub(self.reserved_bytes, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnqueueOutcome {
    Enqueued,
    DroppedQueueFull,
    DroppedByteBudget,
    Closed,
}

#[derive(Clone)]
struct WatcherQueueSender {
    tx: tokio::sync::mpsc::Sender<QueuedEvent>,
    max_bytes: usize,
    metrics: Arc<WatcherMetrics>,
}

impl WatcherQueueSender {
    fn try_enqueue(
        &self,
        content: String,
        memory_type: &'static str,
        tags: Vec<String>,
    ) -> EnqueueOutcome {
        let payload_bytes = event_payload_bytes(&content, memory_type, &tags);
        let reserved = self.metrics.queued_bytes.fetch_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| {
                let next = current.saturating_add(payload_bytes);
                (next <= self.max_bytes).then_some(next)
            },
        );

        if reserved.is_err() {
            let count = self
                .metrics
                .dropped_byte_budget
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            if WatcherMetrics::should_log_drop(count) {
                warn!(
                    dropped_byte_budget = count,
                    max_queue_bytes = self.max_bytes,
                    "Dropping watcher event: queue byte budget exhausted"
                );
            }
            return EnqueueOutcome::DroppedByteBudget;
        }

        let event = QueuedEvent {
            content,
            memory_type,
            tags,
            reserved_bytes: payload_bytes,
            metrics: Arc::clone(&self.metrics),
        };

        match self.tx.try_send(event) {
            Ok(()) => {
                self.metrics.enqueued_total.fetch_add(1, Ordering::Relaxed);
                EnqueueOutcome::Enqueued
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(_dropped)) => {
                let count = self
                    .metrics
                    .dropped_queue_full
                    .fetch_add(1, Ordering::Relaxed)
                    + 1;
                if WatcherMetrics::should_log_drop(count) {
                    warn!(
                        dropped_queue_full = count,
                        "Dropping watcher event: bounded event queue is full"
                    );
                }
                EnqueueOutcome::DroppedQueueFull
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_dropped)) => EnqueueOutcome::Closed,
        }
    }
}

fn bounded_watcher_queue(
    capacity: usize,
    max_bytes: usize,
) -> (
    WatcherQueueSender,
    tokio::sync::mpsc::Receiver<QueuedEvent>,
    Arc<WatcherMetrics>,
) {
    let effective_capacity = capacity.max(1);
    let effective_max_bytes = max_bytes.max(1);
    let (tx, rx) = tokio::sync::mpsc::channel(effective_capacity);
    let metrics = Arc::new(WatcherMetrics::default());
    (
        WatcherQueueSender {
            tx,
            max_bytes: effective_max_bytes,
            metrics: Arc::clone(&metrics),
        },
        rx,
        metrics,
    )
}

fn event_payload_bytes(content: &str, memory_type: &str, tags: &[String]) -> usize {
    let tag_bytes: usize = tags.iter().map(String::len).sum();
    content
        .len()
        .saturating_add(memory_type.len())
        .saturating_add(tag_bytes)
        .max(1)
}

// ---------------------------------------------------------------------------
// HTTP MCP client
// ---------------------------------------------------------------------------

/// JSON-RPC 2.0 envelope targeting `POST /v1/mcp` (`tools/call`).
#[derive(serde::Serialize)]
struct JsonRpcRequest {
    jsonrpc: &'static str,
    id: u64,
    method: &'static str,
    params: Value,
}

impl JsonRpcRequest {
    fn memory_create(
        id: u64,
        content: String,
        memory_type: &str,
        workspace: &str,
        tags: Vec<String>,
    ) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            method: methods::CALL_TOOL,
            params: serde_json::json!({
                "name": "memory_create",
                "arguments": {
                    "content": content,
                    "memory_type": memory_type,
                    "workspace": workspace,
                    "tags": tags,
                }
            }),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WatcherSendError {
    Transport,
    HttpStatus(u16),
    ResponseTooLarge,
    MalformedJson,
    InvalidJsonRpcVersion,
    IdMismatch { expected: u64 },
    JsonRpcError { code: i64 },
    MissingResult,
    McpToolError,
    MissingMemoryConfirmation,
}

/// Context needed to post a single memory event to the Engram HTTP MCP API.
struct MemorySender<'a> {
    client: &'a reqwest::Client,
    engram_url: &'a str,
    api_key: Option<&'a str>,
    workspace: &'a str,
    dry_run: bool,
    metrics: &'a WatcherMetrics,
}

impl<'a> MemorySender<'a> {
    /// Send a single memory to `/v1/mcp` via `tools/call` (`memory_create`).
    ///
    /// Returns `Ok(Some(memory_id))` when persisted, `Ok(None)` in dry-run mode,
    /// and `Err(...)` when transport, HTTP status, JSON-RPC envelope, or domain
    /// execution rejected the call.
    async fn send(
        &self,
        content: String,
        memory_type: &str,
        tags: Vec<String>,
    ) -> Result<Option<i64>, WatcherSendError> {
        if self.dry_run {
            info!(
                workspace = %opaque(self.workspace),
                r#type = memory_type,
                "[dry-run] Would create memory: {}",
                opaque(&content)
            );
            return Ok(None);
        }

        let request_id = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let payload =
            JsonRpcRequest::memory_create(request_id, content, memory_type, self.workspace, tags);
        let url = format!("{}/v1/mcp", self.engram_url.trim_end_matches('/'));

        let mut req = self.client.post(&url).json(&payload);
        if let Some(key) = self.api_key.filter(|k| !k.trim().is_empty()) {
            req = req.bearer_auth(key);
        }

        let mut resp = match req.send().await {
            Ok(resp) => resp,
            Err(e) => {
                self.metrics.send_failed.fetch_add(1, Ordering::Relaxed);
                warn!(error = %opaque(&e), "Failed to send memory to Engram");
                return Err(WatcherSendError::Transport);
            }
        };

        let status = resp.status();
        if status != reqwest::StatusCode::OK {
            self.metrics.send_failed.fetch_add(1, Ordering::Relaxed);
            warn!(
                status = %status,
                "Engram API rejected watcher event with non-2xx/non-200 status"
            );
            return Err(WatcherSendError::HttpStatus(status.as_u16()));
        }

        let body = match read_bounded_response_bytes(&mut resp, MAX_MCP_RESPONSE_BYTES).await {
            Ok(bytes) => bytes,
            Err(err) => {
                self.metrics.send_failed.fetch_add(1, Ordering::Relaxed);
                warn!(reason = ?err, "Failed to read bounded MCP response from Engram");
                return Err(err);
            }
        };

        match validate_memory_create_response(&body, request_id) {
            Ok(memory_id) => {
                self.metrics.sent_ok.fetch_add(1, Ordering::Relaxed);
                debug!(
                    workspace = %opaque(self.workspace),
                    memory_id,
                    "Memory created successfully"
                );
                Ok(Some(memory_id))
            }
            Err(err) => {
                self.metrics.send_failed.fetch_add(1, Ordering::Relaxed);
                log_validation_failure(&err);
                Err(err)
            }
        }
    }
}

async fn read_bounded_response_bytes(
    resp: &mut reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, WatcherSendError> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(WatcherSendError::ResponseTooLarge);
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| WatcherSendError::Transport)?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(WatcherSendError::ResponseTooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn validate_memory_create_response(body: &[u8], expected_id: u64) -> Result<i64, WatcherSendError> {
    let response: McpResponse =
        serde_json::from_slice(body).map_err(|_| WatcherSendError::MalformedJson)?;

    if response.jsonrpc != "2.0" {
        return Err(WatcherSendError::InvalidJsonRpcVersion);
    }

    let got_id = response.id.as_ref().and_then(Value::as_u64);
    if got_id != Some(expected_id) {
        return Err(WatcherSendError::IdMismatch {
            expected: expected_id,
        });
    }

    if let Some(err) = response.error {
        return Err(WatcherSendError::JsonRpcError { code: err.code });
    }

    let Some(result_value) = response.result else {
        return Err(WatcherSendError::MissingResult);
    };

    let tool_result: ToolCallResult =
        serde_json::from_value(result_value).map_err(|_| WatcherSendError::MissingResult)?;

    if tool_result.is_error == Some(true) {
        return Err(WatcherSendError::McpToolError);
    }

    let text_payload = tool_result
        .content
        .iter()
        .find_map(|item| match item {
            ToolContent::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .ok_or(WatcherSendError::MissingMemoryConfirmation)?;

    let created: Value = serde_json::from_str(text_payload)
        .map_err(|_| WatcherSendError::MissingMemoryConfirmation)?;

    if created.get("error").is_some()
        || created.get("status").and_then(Value::as_str) == Some("error")
    {
        return Err(WatcherSendError::McpToolError);
    }

    created
        .get("id")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .ok_or(WatcherSendError::MissingMemoryConfirmation)
}

fn log_validation_failure(err: &WatcherSendError) {
    match err {
        WatcherSendError::JsonRpcError { code } => {
            warn!(
                jsonrpc_code = *code,
                "Engram API rejected watcher event with JSON-RPC error"
            );
        }
        WatcherSendError::McpToolError => {
            warn!("Engram API rejected watcher event with MCP tool error");
        }
        WatcherSendError::IdMismatch { expected } => {
            warn!(
                expected_id = *expected,
                "Engram API response rejected due to JSON-RPC id mismatch"
            );
        }
        WatcherSendError::MalformedJson
        | WatcherSendError::InvalidJsonRpcVersion
        | WatcherSendError::MissingResult
        | WatcherSendError::MissingMemoryConfirmation
        | WatcherSendError::ResponseTooLarge => {
            warn!(
                reason = ?err,
                "Engram API response rejected due to invalid MCP confirmation payload"
            );
        }
        WatcherSendError::Transport | WatcherSendError::HttpStatus(_) => {}
    }
}

// ---------------------------------------------------------------------------
// Watcher orchestration
// ---------------------------------------------------------------------------

struct FsWatcherHandle {
    stop_tx: stdmpsc::SyncSender<()>,
    join_handle: std::thread::JoinHandle<()>,
}

/// Spawn the file system watcher in a dedicated thread.
fn start_fs_watcher(config: &WatcherConfig, tx: WatcherQueueSender) -> Option<FsWatcherHandle> {
    if !config.file_watcher.enabled || config.file_watcher.paths.is_empty() {
        info!("File watcher disabled or no paths configured — skipping");
        return None;
    }

    let fs_config = config.file_watcher.clone();

    let callback = move |event: FileEvent| {
        let content = event.to_memory_content();
        let tags = vec![
            "watcher".to_string(),
            "file-system".to_string(),
            event.kind.to_string(),
        ];
        let _ = tx.try_enqueue(content, "note", tags);
    };

    match FsWatcher::new(fs_config, callback) {
        Ok((watcher, stop_tx)) => {
            let join_handle = std::thread::Builder::new()
                .name("engram-fs-watcher".to_string())
                .spawn(move || {
                    info!("File system watcher thread started");
                    watcher.run();
                    info!("File system watcher thread exiting");
                })
                .expect("Failed to spawn fs-watcher thread");
            Some(FsWatcherHandle {
                stop_tx,
                join_handle,
            })
        }
        Err(e) => {
            error!(error = %opaque(&e), "Failed to create file system watcher");
            None
        }
    }
}

/// Run the browser history poller in a Tokio task.
fn start_browser_watcher(
    config: &WatcherConfig,
    tx: WatcherQueueSender,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    if !config.browser.enabled {
        info!("Browser watcher disabled — skipping");
        return None;
    }

    let browser_config = config.browser.clone();
    let poll_interval = Duration::from_secs(browser_config.poll_interval_secs);

    Some(tokio::spawn(async move {
        let mut watcher = BrowserWatcher::new(browser_config);
        let initial_since = Utc::now();

        info!(?poll_interval, "Browser watcher started");

        loop {
            let shutdown = tokio::time::timeout(poll_interval, shutdown_rx.changed()).await;

            if shutdown.is_ok() {
                info!("Browser watcher received shutdown signal");
                break;
            }

            let visits = watcher.poll(initial_since);
            for visit in visits {
                let content = BrowserWatcher::visit_to_memory_content(&visit);
                let tags = vec![
                    "watcher".to_string(),
                    "browser-history".to_string(),
                    visit.browser.clone(),
                ];
                if tx.try_enqueue(content, "note", tags) == EnqueueOutcome::Closed {
                    break;
                }
            }
        }

        info!("Browser watcher task exiting");
    }))
}

/// Run the app focus poller in a Tokio task.
fn start_app_focus_watcher(
    config: &WatcherConfig,
    tx: WatcherQueueSender,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    if !config.app_focus.enabled {
        info!("App focus watcher disabled — skipping");
        return None;
    }

    let app_focus_config = config.app_focus.clone();
    let poll_interval = Duration::from_secs(app_focus_config.poll_interval_secs);

    Some(tokio::spawn(async move {
        let mut watcher = AppFocusWatcher::new(app_focus_config);

        info!(?poll_interval, "App focus watcher started");

        loop {
            let shutdown = tokio::time::timeout(poll_interval, shutdown_rx.changed()).await;

            if shutdown.is_ok() {
                info!("App focus watcher received shutdown signal");
                break;
            }

            watcher.tick();

            for event in watcher.drain_completed_events() {
                let content = event.to_memory_content();
                let tags = vec!["watcher".to_string(), "app-focus".to_string()];
                if tx.try_enqueue(content, "episodic", tags) == EnqueueOutcome::Closed {
                    break;
                }
            }
        }

        info!("App focus watcher task exiting");
    }))
}

async fn drain_or_abort_consumer(
    mut consumer: tokio::task::JoinHandle<()>,
    drain_timeout: Duration,
) -> bool {
    if tokio::time::timeout(drain_timeout, &mut consumer)
        .await
        .is_ok()
    {
        false
    } else {
        consumer.abort();
        let _ = consumer.await;
        true
    }
}

fn build_watcher_http_client() -> reqwest::Client {
    const LOOPBACK_NO_PROXY: &str = "127.0.0.1,localhost,::1,[::1]";
    let existing = std::env::var("NO_PROXY")
        .ok()
        .or_else(|| std::env::var("no_proxy").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let combined = match existing {
        Some(ex) => format!("{LOOPBACK_NO_PROXY},{ex}"),
        None => LOOPBACK_NO_PROXY.to_string(),
    };
    let no_proxy = reqwest::NoProxy::from_string(&combined);
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10));
    for (keys, kind) in [
        (["HTTP_PROXY", "http_proxy"], 0u8),
        (["HTTPS_PROXY", "https_proxy"], 1u8),
        (["ALL_PROXY", "all_proxy"], 2u8),
    ] {
        if let Some(val) = keys.iter().find_map(|k| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        }) {
            let proxy = match kind {
                0 => reqwest::Proxy::http(&val),
                1 => reqwest::Proxy::https(&val),
                _ => reqwest::Proxy::all(&val),
            };
            if let Ok(p) = proxy {
                builder = builder.proxy(p.no_proxy(no_proxy.clone()));
            }
        }
    }
    builder.build().expect("Failed to build HTTP client")
}

fn resolve_effective_api_key(
    config_key: Option<String>,
    env_key: Option<String>,
) -> Option<String> {
    config_key
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            env_key
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

#[tokio::main]
async fn main() {
    let args = Args::parse();

    let filter = if args.verbose {
        "engram_watcher=debug,engram=debug"
    } else {
        "engram_watcher=info,engram=info"
    };

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter)),
        )
        .init();

    let config = match args.config {
        Some(ref path) => match WatcherConfig::load(path) {
            Ok(cfg) => {
                info!(path = %path_label(path), "Loaded watcher config");
                cfg
            }
            Err(e) => {
                error!(error = %opaque(&e), "Failed to load config; using defaults");
                WatcherConfig::default()
            }
        },
        None => {
            let cfg = WatcherConfig::load_or_default();
            info!("Loaded watcher config (default path)");
            cfg
        }
    };

    info!(
        engram_url = %opaque(&config.engram_url),
        workspace = %opaque(&config.workspace),
        dry_run = args.dry_run,
        queue_capacity = DEFAULT_QUEUE_CAPACITY,
        max_queue_bytes = DEFAULT_MAX_QUEUE_BYTES,
        "Engram watcher daemon starting"
    );

    let http_client = build_watcher_http_client();

    let (event_tx, mut event_rx, metrics) =
        bounded_watcher_queue(DEFAULT_QUEUE_CAPACITY, DEFAULT_MAX_QUEUE_BYTES);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let fs_handle = start_fs_watcher(&config, event_tx.clone());
    let browser_handle = start_browser_watcher(&config, event_tx.clone(), shutdown_rx.clone());
    let app_focus_handle = start_app_focus_watcher(&config, event_tx.clone(), shutdown_rx.clone());

    drop(event_tx);

    let engram_url = config.engram_url.clone();
    let api_key = resolve_effective_api_key(
        config.api_key.clone(),
        std::env::var("ENGRAM_HTTP_API_KEY").ok(),
    );
    let workspace = config.workspace.clone();
    let dry_run = args.dry_run;
    let consumer_metrics = Arc::clone(&metrics);

    let consumer = tokio::spawn(async move {
        let sender = MemorySender {
            client: &http_client,
            engram_url: &engram_url,
            api_key: api_key.as_deref(),
            workspace: &workspace,
            dry_run,
            metrics: &consumer_metrics,
        };
        while let Some(event) = event_rx.recv().await {
            let content = event.content.clone();
            let memory_type = event.memory_type;
            let tags = event.tags.clone();
            drop(event);
            let _ = sender.send(content, memory_type, tags).await;
        }
        info!("Event consumer task exiting");
    });

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            info!("Received Ctrl-C; initiating graceful shutdown");
        }
    }

    let _ = shutdown_tx.send(true);

    if let Some(handle) = fs_handle {
        let _ = handle.stop_tx.send(());
        let _ = tokio::time::timeout(
            Duration::from_millis(150),
            tokio::task::spawn_blocking(move || {
                let _ = handle.join_handle.join();
            }),
        )
        .await;
    }
    if let Some(handle) = browser_handle {
        let _ = tokio::time::timeout(Duration::from_millis(100), handle).await;
    }
    if let Some(handle) = app_focus_handle {
        let _ = tokio::time::timeout(Duration::from_millis(100), handle).await;
    }

    let aborted_in_flight = drain_or_abort_consumer(consumer, SHUTDOWN_DRAIN_TIMEOUT).await;

    info!(
        sent_ok = metrics.sent_ok.load(Ordering::Relaxed),
        send_failed = metrics.send_failed.load(Ordering::Relaxed),
        dropped_queue_full = metrics.dropped_queue_full.load(Ordering::Relaxed),
        dropped_byte_budget = metrics.dropped_byte_budget.load(Ordering::Relaxed),
        aborted_in_flight,
        "Engram watcher daemon stopped"
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use std::path::Path;
    use tempfile::NamedTempFile;

    #[test]
    fn test_load_valid_toml_config() {
        let toml = r#"
            engram_url = "http://localhost:9999"
            api_key = "sk_test_abc"
            workspace = "test-workspace"
            poll_interval_secs = 120

            [file_watcher]
            enabled = true
            paths = ["/tmp"]
            extensions = ["rs", "md"]
            debounce_ms = 200

            [browser]
            enabled = false

            [app_focus]
            enabled = false
        "#;

        let tmp = NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), toml).unwrap();

        let cfg = WatcherConfig::load(tmp.path()).expect("should parse");
        assert_eq!(cfg.engram_url, "http://localhost:9999");
        assert_eq!(cfg.api_key.as_deref(), Some("sk_test_abc"));
        assert_eq!(cfg.workspace, "test-workspace");
        assert_eq!(cfg.poll_interval_secs, 120);
        assert!(cfg.file_watcher.enabled);
        assert_eq!(cfg.file_watcher.extensions, vec!["rs", "md"]);
        assert!(!cfg.browser.enabled);
        assert!(!cfg.app_focus.enabled);
    }

    #[test]
    fn test_load_missing_config_returns_error() {
        let result = WatcherConfig::load(Path::new("/nonexistent/watcher.toml"));
        assert!(result.is_err(), "missing file should return Err");
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("watcher.toml") || err_msg.contains("Cannot read"),
            "error should mention the path or problem: {err_msg}"
        );
    }

    #[test]
    fn test_default_config_values() {
        let cfg = WatcherConfig::default();
        assert_eq!(cfg.engram_url, "http://localhost:3000");
        assert_eq!(cfg.workspace, "watcher");
        assert!(cfg.api_key.is_none());
        assert_eq!(cfg.poll_interval_secs, 300);
        assert!(cfg.file_watcher.enabled);
        assert!(!cfg.browser.enabled);
        assert!(!cfg.app_focus.enabled);
    }

    #[test]
    fn test_cli_dry_run_flag() {
        let args = Args::try_parse_from(["engram-watcher", "--dry-run"]).unwrap();
        assert!(args.dry_run);
        assert!(!args.verbose);
        assert!(args.config.is_none());
    }

    #[test]
    fn test_cli_verbose_flag() {
        let args = Args::try_parse_from(["engram-watcher", "--verbose"]).unwrap();
        assert!(args.verbose);
        assert!(!args.dry_run);
    }

    #[test]
    fn test_cli_config_path() {
        let args =
            Args::try_parse_from(["engram-watcher", "--config", "/tmp/my-watcher.toml"]).unwrap();
        assert_eq!(args.config, Some(PathBuf::from("/tmp/my-watcher.toml")));
    }

    #[test]
    fn test_cli_combined_flags() {
        let args = Args::try_parse_from([
            "engram-watcher",
            "--config",
            "/tmp/cfg.toml",
            "--dry-run",
            "--verbose",
        ])
        .unwrap();
        assert!(args.dry_run);
        assert!(args.verbose);
        assert_eq!(args.config, Some(PathBuf::from("/tmp/cfg.toml")));
    }

    #[test]
    fn test_json_rpc_request_uses_mcp_tools_call_contract() {
        let req = JsonRpcRequest::memory_create(
            42,
            "hello".to_string(),
            "note",
            "watcher",
            vec!["watcher".to_string(), "file-system".to_string()],
        );
        let value = serde_json::to_value(&req).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], 42);
        assert_eq!(value["method"], "tools/call");
        assert_eq!(value["params"]["name"], "memory_create");
        assert_eq!(value["params"]["arguments"]["content"], "hello");
        assert_eq!(value["params"]["arguments"]["memory_type"], "note");
        assert_eq!(value["params"]["arguments"]["workspace"], "watcher");
    }

    #[test]
    fn test_partial_toml_uses_defaults() {
        let toml = r#"
            engram_url = "http://engram.local:4000"
        "#;
        let tmp = NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), toml).unwrap();

        let cfg = WatcherConfig::load(tmp.path()).unwrap();
        assert_eq!(cfg.engram_url, "http://engram.local:4000");
        assert_eq!(cfg.workspace, "watcher");
        assert!(cfg.api_key.is_none());
        assert_eq!(cfg.poll_interval_secs, 300);
    }

    #[tokio::test]
    async fn v02_v03_sender_validates_jsonrpc_error_tool_is_error_id_and_malformed_body() {
        let step = Arc::new(AtomicU64::new(0));
        let step_handler = Arc::clone(&step);

        let app = Router::new().route(
            "/v1/mcp",
            post(move |Json(req): Json<Value>| {
                let n = step_handler.fetch_add(1, Ordering::SeqCst);
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                async move {
                    match n {
                        // 0: HTTP 200 with JSON-RPC error (-32601)
                        0 => axum::response::IntoResponse::into_response(Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": -32601, "message": "Method not found"}
                        }))),
                        // 1: HTTP 200 with MCP ToolCallResult isError = true
                        1 => axum::response::IntoResponse::into_response(Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "isError": true,
                                "content": [{"type": "text", "text": "{\"error\":\"permission_denied\"}"}]
                            }
                        }))),
                        // 2: HTTP 200 with mismatched id
                        2 => axum::response::IntoResponse::into_response(Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 999_999_999u64,
                            "result": {
                                "content": [{"type": "text", "text": "{\"id\": 7}"}]
                            }
                        }))),
                        // 3: HTTP 200 with malformed body
                        3 => axum::response::IntoResponse::into_response("<<<not-valid-json>>>"),
                        // 4: HTTP 200 with missing memory id confirmation
                        4 => axum::response::IntoResponse::into_response(Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{"type": "text", "text": "{}"}]
                            }
                        }))),
                        // 5: Valid MCP memory_create confirmation
                        _ => axum::response::IntoResponse::into_response(Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{"type": "text", "text": "{\"id\": 17, \"workspace\": \"watcher\"}"}]
                            }
                        }))),
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let metrics = WatcherMetrics::default();
        let url = format!("http://{addr}");
        let sender = MemorySender {
            client: &client,
            engram_url: &url,
            api_key: Some("secret"),
            workspace: "watcher",
            dry_run: false,
            metrics: &metrics,
        };

        assert_eq!(
            sender.send("a".into(), "note", vec![]).await,
            Err(WatcherSendError::JsonRpcError { code: -32601 })
        );
        assert_eq!(
            sender.send("b".into(), "note", vec![]).await,
            Err(WatcherSendError::McpToolError)
        );
        assert!(matches!(
            sender.send("c".into(), "note", vec![]).await,
            Err(WatcherSendError::IdMismatch { .. })
        ));
        assert_eq!(
            sender.send("d".into(), "note", vec![]).await,
            Err(WatcherSendError::MalformedJson)
        );
        assert_eq!(
            sender.send("e".into(), "note", vec![]).await,
            Err(WatcherSendError::MissingMemoryConfirmation)
        );
        assert_eq!(sender.send("ok".into(), "note", vec![]).await, Ok(Some(17)));

        assert_eq!(metrics.send_failed.load(Ordering::Relaxed), 5);
        assert_eq!(metrics.sent_ok.load(Ordering::Relaxed), 1);

        server_task.abort();
    }

    #[test]
    fn v04_bounded_queue_enforces_item_and_byte_caps_and_releases_bytes_on_drop() {
        let (tx, mut rx, metrics) = bounded_watcher_queue(3, 40);

        // Each event uses 10 ("0123456789") + 4 ("note") = 14 bytes.
        // 2 events = 28 bytes <= 40; 3rd event = 42 bytes > 40 -> DroppedByteBudget!
        assert_eq!(
            tx.try_enqueue("0123456789".into(), "note", vec![]),
            EnqueueOutcome::Enqueued
        );
        assert_eq!(
            tx.try_enqueue("0123456789".into(), "note", vec![]),
            EnqueueOutcome::Enqueued
        );
        assert_eq!(metrics.queued_bytes.load(Ordering::Acquire), 28);

        assert_eq!(
            tx.try_enqueue("0123456789".into(), "note", vec![]),
            EnqueueOutcome::DroppedByteBudget
        );
        assert_eq!(metrics.dropped_byte_budget.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.queued_bytes.load(Ordering::Acquire), 28);

        // Tiny events ("x" + "note" = 5 bytes): 28 + 5 = 33 <= 40 fills slot 3;
        // 4th item (33 + 5 = 38 <= 40) hits channel capacity 3 -> DroppedQueueFull,
        // and its Drop guard must immediately restore queued_bytes to 33!
        assert_eq!(
            tx.try_enqueue("x".into(), "note", vec![]),
            EnqueueOutcome::Enqueued
        );
        assert_eq!(metrics.queued_bytes.load(Ordering::Acquire), 33);

        assert_eq!(
            tx.try_enqueue("y".into(), "note", vec![]),
            EnqueueOutcome::DroppedQueueFull
        );
        assert_eq!(metrics.dropped_queue_full.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.queued_bytes.load(Ordering::Acquire), 33);

        // Drain all 3 items and verify queued_bytes returns to 0.
        while rx.try_recv().is_ok() {}
        assert_eq!(metrics.queued_bytes.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn v05_shutdown_drains_fast_work_and_aborts_stalled_work_without_byte_leak() {
        let (tx, mut rx, metrics) = bounded_watcher_queue(8, 1024);
        assert_eq!(
            tx.try_enqueue("fast-item".into(), "note", vec![]),
            EnqueueOutcome::Enqueued
        );
        drop(tx);

        let fast = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                drop(ev);
            }
        });
        assert!(
            !drain_or_abort_consumer(fast, Duration::from_millis(200)).await,
            "fast consumer should finish cleanly before timeout"
        );
        assert_eq!(metrics.queued_bytes.load(Ordering::Acquire), 0);

        // Stalled consumer holding a queued item across shutdown deadline:
        let (tx2, mut rx2, metrics2) = bounded_watcher_queue(8, 1024);
        assert_eq!(
            tx2.try_enqueue("stalled-item".into(), "note", vec![]),
            EnqueueOutcome::Enqueued
        );
        let stalled = tokio::spawn(async move {
            let _held = rx2.recv().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        assert!(
            drain_or_abort_consumer(stalled, Duration::from_millis(40)).await,
            "stalled consumer must be aborted at deadline"
        );
        drop(tx2);
        assert_eq!(
            metrics2.queued_bytes.load(Ordering::Acquire),
            0,
            "aborting consumer must release reserved bytes via Drop"
        );
    }

    #[test]
    fn resolve_effective_api_key_trims_and_prefers_config_over_env() {
        assert_eq!(
            resolve_effective_api_key(Some("  cfg-key  ".into()), Some("env-key".into())),
            Some("cfg-key".into())
        );
        assert_eq!(
            resolve_effective_api_key(Some("   ".into()), Some("  env-key  ".into())),
            Some("env-key".into())
        );
        assert_eq!(
            resolve_effective_api_key(None, Some("env-fallback".into())),
            Some("env-fallback".into())
        );
        assert_eq!(
            resolve_effective_api_key(Some("".into()), Some("  ".into())),
            None
        );
    }

    #[tokio::test]
    async fn sender_rejects_oversized_mcp_responses_above_one_mib() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Case 0: Known Content-Length > MAX_MCP_RESPONSE_BYTES via Axum
        let app = Router::new().route(
            "/v1/mcp",
            post(|| async {
                let oversized = "x".repeat(MAX_MCP_RESPONSE_BYTES + 64);
                axum::response::IntoResponse::into_response(oversized)
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = build_watcher_http_client();
        let metrics = WatcherMetrics::default();
        let url = format!("http://{addr}");
        let sender = MemorySender {
            client: &client,
            engram_url: &url,
            api_key: None,
            workspace: "watcher",
            dry_run: false,
            metrics: &metrics,
        };

        assert_eq!(
            sender.send("ev1".into(), "note", vec![]).await,
            Err(WatcherSendError::ResponseTooLarge)
        );
        server_task.abort();

        // Case 1: Chunked Transfer-Encoding (no Content-Length) streaming > MAX_MCP_RESPONSE_BYTES
        let chunk_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chunk_addr = chunk_listener.local_addr().unwrap();
        let chunk_server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = chunk_listener.accept().await {
                let mut req_buf = vec![0u8; 4096];
                let _ = sock.read(&mut req_buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\n\r\n")
                    .await;
                let chunk_len = (MAX_MCP_RESPONSE_BYTES / 2) + 128;
                let header = format!("{chunk_len:x}\r\n");
                let payload = vec![b'y'; chunk_len];
                for _ in 0..2 {
                    if sock.write_all(header.as_bytes()).await.is_err() {
                        break;
                    }
                    if sock.write_all(&payload).await.is_err() {
                        break;
                    }
                    if sock.write_all(b"\r\n").await.is_err() {
                        break;
                    }
                }
                let _ = sock.write_all(b"0\r\n\r\n").await;
            }
        });

        let chunk_url = format!("http://{chunk_addr}");
        let chunk_sender = MemorySender {
            client: &client,
            engram_url: &chunk_url,
            api_key: None,
            workspace: "watcher",
            dry_run: false,
            metrics: &metrics,
        };
        assert_eq!(
            chunk_sender.send("ev2".into(), "note", vec![]).await,
            Err(WatcherSendError::ResponseTooLarge)
        );
        assert_eq!(metrics.send_failed.load(Ordering::Relaxed), 2);
        assert_eq!(metrics.sent_ok.load(Ordering::Relaxed), 0);

        let _ = chunk_server.await;
    }
}
