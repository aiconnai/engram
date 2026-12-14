use std::convert::Infallible;
use std::time::Duration;

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
    Extension,
};
use serde::Deserialize;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::{Stream, StreamExt};

use super::request_id::RequestId;
use super::{authenticate_transport_principal, AppState};
use crate::auth::{Permission, ResourceType, TransportPrincipal};
use crate::mcp::progress::ProgressNotification;
use crate::mcp::workspace_guard::DEFAULT_WORKSPACE;
use crate::observability::{CorrelationId, OperationEvent};
use crate::realtime::{EventType, RealtimeEvent};
use crate::types::normalize_workspace;

// ---------------------------------------------------------------------------
// SSE query parameters
// ---------------------------------------------------------------------------

/// Query parameters for the `GET /v1/events` SSE endpoint.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct EventsQuery {
    /// Comma-separated list of event types to subscribe to.
    /// Accepted values: `memory_created`, `memory_updated`, `memory_deleted`,
    /// `crossref_created`, `crossref_deleted`, `sync_started`, `sync_completed`,
    /// `sync_failed`.
    /// If omitted, all event types are streamed.
    pub(super) event_types: Option<String>,

    /// Filter events to a specific workspace (matched against `data.workspace`).
    /// If omitted, a restricted principal receives events only for its
    /// workspace; a principal allowed to read all workspaces gets all events.
    pub(super) workspace: Option<String>,
}

impl EventsQuery {
    /// Parse the `event_types` query param into a `Vec<EventType>`.
    /// Unknown tokens are silently ignored.
    pub(super) fn parsed_event_types(&self) -> Option<Vec<EventType>> {
        let raw = self.event_types.as_deref()?;
        let types: Vec<EventType> = raw
            .split(',')
            .filter_map(|s| parse_event_type(s.trim()))
            .collect();
        if types.is_empty() {
            None
        } else {
            Some(types)
        }
    }
}

/// Parse a snake_case string into an `EventType`.
pub(super) fn parse_event_type(s: &str) -> Option<EventType> {
    match s {
        "memory_created" => Some(EventType::MemoryCreated),
        "memory_updated" => Some(EventType::MemoryUpdated),
        "memory_deleted" => Some(EventType::MemoryDeleted),
        "crossref_created" => Some(EventType::CrossrefCreated),
        "crossref_deleted" => Some(EventType::CrossrefDeleted),
        "sync_started" => Some(EventType::SyncStarted),
        "sync_completed" => Some(EventType::SyncCompleted),
        "sync_failed" => Some(EventType::SyncFailed),
        "progress" => Some(EventType::Progress),
        _ => None,
    }
}

/// Serialize an `EventType` to its SSE `event:` field string.
pub(super) fn event_type_to_str(et: EventType) -> &'static str {
    match et {
        EventType::MemoryCreated => "memory_created",
        EventType::MemoryUpdated => "memory_updated",
        EventType::MemoryDeleted => "memory_deleted",
        EventType::CrossrefCreated => "crossref_created",
        EventType::CrossrefDeleted => "crossref_deleted",
        EventType::SyncStarted => "sync_started",
        EventType::SyncCompleted => "sync_completed",
        EventType::SyncFailed => "sync_failed",
        EventType::Progress => "progress",
    }
}

// ---------------------------------------------------------------------------
// SSE handler
// ---------------------------------------------------------------------------

/// Reconnection backoff hint sent to SSE clients (milliseconds).
pub(super) const SSE_RETRY_MS: u64 = 3000;

/// Convert a `RealtimeEvent` into an SSE `Event`, stamping the `id:` field
/// with `seq_id` when present.
pub(super) fn realtime_event_to_sse(event: &RealtimeEvent) -> Event {
    let event_type_str = event_type_to_str(event.event_type);
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    let mut sse = Event::default().event(event_type_str).data(data);
    if let Some(id) = event.seq_id {
        sse = sse.id(format!("{id}"));
    }
    sse
}

/// Convert a `ProgressNotification` into an SSE `Event` with event type `progress`.
///
/// The full JSON-RPC notification is placed in the `data:` field so that SSE
/// clients can parse it identically to the stdio transport wire format.
#[allow(dead_code)]
pub(super) fn progress_to_sse(notification: &ProgressNotification) -> Event {
    let data = serde_json::to_string(notification).unwrap_or_else(|_| "{}".to_string());
    Event::default().event("progress").data(data)
}

/// Compute and authorize the same workspace that replay and live delivery use.
/// `Ok(None)` is reserved for principals allowed to read all workspaces.
pub(super) fn authorized_workspace_filter(
    principal: &TransportPrincipal,
    requested: Option<&str>,
) -> Result<Option<String>, StatusCode> {
    if !principal.has_permission(Permission::Read, ResourceType::Memory) {
        return Err(StatusCode::FORBIDDEN);
    }
    let effective = requested.or_else(|| match principal {
        TransportPrincipal::AnonymousLoopback(_) => Some(DEFAULT_WORKSPACE),
        _ => principal.auth_context().namespace.as_deref(),
    });
    let workspace = effective
        .map(normalize_workspace)
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if !principal.allows_workspace(workspace.as_deref()) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(workspace)
}

/// `GET /v1/events` — resumable Server-Sent Events stream of `RealtimeEvent`s.
///
/// Each event is sent as:
/// ```text
/// id: <seq_id>
/// event: <event_type>
/// data: <JSON of RealtimeEvent>
/// retry: 3000
/// ```
///
/// **Resumable streams:** clients that reconnect after a drop should include
/// the `Last-Event-Id` header set to the last `id` value they received.
/// The server will replay all buffered events with a higher sequence number
/// before continuing with the live stream.
///
/// Query parameters:
/// - `event_types` — comma-separated list of event types to subscribe to
/// - `workspace` — filter events by workspace (matched against `data.workspace`)
///
/// Requires `Authorization: Bearer <token>` when the server was started with an API key.
pub(super) async fn handle_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    request_id: Option<Extension<RequestId>>,
    Query(query): Query<EventsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    let started = std::time::Instant::now();
    let correlation = request_id
        .map(|Extension(id)| id.0)
        .unwrap_or_else(CorrelationId::generate);
    let reject = |status: StatusCode, outcome: &'static str| {
        OperationEvent::new(
            "http.events",
            correlation.as_str(),
            outcome,
            started.elapsed(),
        )
        .http(None, None, status.as_u16())
        .failed(true)
        .emit();
        status
    };
    let principal = match authenticate_transport_principal(&state.api_key, &headers) {
        Ok(principal) => principal,
        Err(_) => {
            state.metrics.on_events_request(true, false);
            return Err(reject(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
    };
    let workspace_filter = match authorized_workspace_filter(&principal, query.workspace.as_deref())
    {
        Ok(workspace) => workspace,
        Err(status) => {
            let forbidden = status == StatusCode::FORBIDDEN;
            state.metrics.on_events_request(forbidden, false);
            let outcome = if forbidden {
                "forbidden"
            } else {
                "invalid_workspace"
            };
            return Err(reject(status, outcome));
        }
    };

    // If realtime is not enabled, return 503.
    let manager = match state.realtime {
        Some(m) => m,
        None => {
            state.metrics.on_events_request(false, true);
            return Err(reject(StatusCode::SERVICE_UNAVAILABLE, "unavailable"));
        }
    };

    state.metrics.on_events_request(false, false);
    // Held by the stream below: `events_active` drops when the client goes away.
    let open_stream = state.metrics.on_events_stream_opened();
    OperationEvent::new(
        "http.events",
        correlation.as_str(),
        "stream_opened",
        started.elapsed(),
    )
    .http(None, None, StatusCode::OK.as_u16())
    .emit();

    // Parse Last-Event-Id header for replay support.
    let last_event_id: Option<u64> = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    // Build a filter closure reused for both replay and live events.
    let event_type_filter = query.parsed_event_types();
    let apply_filters = move |event: &RealtimeEvent| -> bool {
        event_type_filter
            .as_ref()
            .is_none_or(|types| types.contains(&event.event_type))
            && workspace_filter
                .as_deref()
                .is_none_or(|workspace| event.workspace() == Some(workspace))
    };

    // Subscribe to the live broadcast channel *before* draining the buffer so
    // we don't miss any events that arrive between the two operations.
    let rx = manager.subscribe();
    let broadcast_stream = BroadcastStream::new(rx);

    // Build the replay burst (may be empty if no Last-Event-Id or nothing to replay).
    let replay_events: Vec<Result<Event, Infallible>> = if let Some(last_id) = last_event_id {
        manager
            .get_events_after(last_id)
            .into_iter()
            .filter(|e| apply_filters(e))
            .map(|e| Ok::<Event, Infallible>(realtime_event_to_sse(&e)))
            .collect()
    } else {
        vec![]
    };

    let replay_stream = tokio_stream::iter(replay_events);

    // Live stream from broadcast channel.
    let live_stream = broadcast_stream.filter_map(move |result| {
        match result {
            // Lagged: the receiver fell behind — skip dropped events without crashing.
            Err(_lagged) => None,
            Ok(event) => {
                if !apply_filters(&event) {
                    return None;
                }
                Some(Ok::<Event, Infallible>(realtime_event_to_sse(&event)))
            }
        }
    });

    // Chain: replay burst first, then live events.
    let combined = replay_stream.chain(live_stream);

    // Prepend a `retry:` field so clients know the reconnection backoff.
    // The retry directive is sent as a synthetic SSE comment event emitted once
    // at the start of the stream.
    let retry_event = std::iter::once(Ok::<Event, Infallible>(
        Event::default().retry(Duration::from_millis(SSE_RETRY_MS)),
    ));
    let full_stream = tokio_stream::iter(retry_event)
        .chain(combined)
        .map(move |item| {
            let _open = &open_stream;
            item
        });

    Ok(Sse::new(full_stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(30))))
}
