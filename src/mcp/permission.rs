//! Permission-mode classification for MCP tools.
//!
//! This is an opt-in guard. When no explicit permission mode is configured, MCP
//! dispatch preserves the existing local-first behavior.

use serde_json::{json, Value};

use super::tools::TOOL_DEFINITIONS;
#[cfg(test)]
use crate::auth::PermissionSet;
use crate::auth::TransportPrincipal;
use crate::observability::{record_permission_denied, PermissionDeniedReason};

pub(crate) use crate::auth::access::allows_all_workspaces;
use crate::auth::access::{
    check_environment_mode, markdown_required_mode, principal_allows_mode,
    principal_permission_mode, ModeDenial, MODE_ENV,
};

const ADMIN_TOOLS: &[&str] = &[
    "agent_deregister",
    "agent_register",
    "embedding_cache_clear",
    "identity_delete",
    "memory_cache_clear",
    "memory_delete",
    "memory_delete_batch",
    "memory_events_clear",
    "memory_grant_access",
    "memory_revoke_access",
    "retention_policy_delete",
    "search_cache_clear",
    "session_delete",
    "workspace_delete",
];

const MAINTENANCE_TOOLS: &[&str] = &[
    "lifecycle_run",
    "meilisearch_reindex",
    "memory_archive_old",
    "memory_cleanup_expired",
    "memory_embedding_migrate",
    "memory_migrate_images",
    "memory_rebuild_crossrefs",
    "memory_rebuild_embeddings",
    "pending_injections_cleanup",
    "retention_policy_apply",
    "sync_cleanup",
];

pub use crate::auth::access::PermissionMode;

/// Names the dispatcher routes to the same handler as a catalog tool. They must
/// be classified exactly like their canonical tool (never fail open).
const DISPATCH_ALIASES: &[(&str, &str)] = &[
    ("graph_predict_links", "memory_predict_links"),
    ("graph_cluster_concepts", "memory_cluster_concepts"),
];

/// Parameters that make an otherwise read-only tool write. A call carrying a
/// non-null value other than `false` requires at least `scoped_write`. File
/// exports additionally require the mode determined by `markdown_required_mode`.
const WRITE_FLAG_PARAMS: &[(&str, &str)] = &[
    ("memory_predict_links", "auto_apply"),
    ("palace_visualize", "output_path"),
    ("sync_state", "update_version"),
];

/// Write-flag parameters of `tool_name` (aliases resolved as in enforcement).
fn write_flag_params(tool_name: &str) -> Vec<&'static str> {
    let canonical = canonical_tool_name(tool_name);
    WRITE_FLAG_PARAMS
        .iter()
        .filter(|(tool, _)| *tool == canonical)
        .map(|(_, flag)| *flag)
        .collect()
}

/// Bare arguments that set every given write flag, to ask enforcement for the
/// mode such a call requires.
fn flag_probe(flags: &[&str]) -> Value {
    Value::Object(
        flags
            .iter()
            .map(|flag| ((*flag).to_string(), Value::Bool(true)))
            .collect(),
    )
}

/// Resolve a dispatcher alias to the catalog tool it executes.
pub fn canonical_tool_name(tool_name: &str) -> &str {
    DISPATCH_ALIASES
        .iter()
        .find(|(alias, _)| *alias == tool_name)
        .map(|(_, canonical)| *canonical)
        .unwrap_or(tool_name)
}

pub fn required_mode(tool_name: &str) -> Option<PermissionMode> {
    let tool_name = canonical_tool_name(tool_name);
    let tool = TOOL_DEFINITIONS
        .iter()
        .find(|tool| tool.name == tool_name)?;

    if ADMIN_TOOLS.contains(&tool_name) {
        return Some(PermissionMode::Admin);
    }
    if MAINTENANCE_TOOLS.contains(&tool_name) {
        return Some(PermissionMode::Maintenance);
    }
    // sync_state advertises that it can mutate, but its baseline operation
    // reads. required_mode_for_call raises the mode only when an update is requested.
    if tool_name == "sync_state" || tool.annotations.read_only_hint == Some(true) {
        return Some(PermissionMode::ReadOnly);
    }
    if tool.annotations.destructive_hint == Some(true) {
        return Some(PermissionMode::Admin);
    }

    Some(PermissionMode::ScopedWrite)
}

/// Mode required for one concrete call. Unknown tools require `admin` (fail
/// closed); write flags raise a read-only tool to `scoped_write`. Flags are
/// read from the bare arguments.
pub fn required_mode_for_call(tool_name: &str, params: &Value) -> PermissionMode {
    let base = required_mode(tool_name).unwrap_or(PermissionMode::Admin);
    let canonical = canonical_tool_name(tool_name);
    // Workspace write permission does not grant arbitrary server filesystem
    // access. Only the administrator's configured export root permits it.
    if matches!(
        canonical,
        "memory_export_markdown" | "memory_import_markdown"
    ) {
        return markdown_required_mode();
    }
    // `palace_visualize` is read-only until it is asked to save its rendering
    // to a server path; that is the same filesystem write as a Markdown export.
    if canonical == "palace_visualize"
        && params
            .get("output_path")
            .is_some_and(|value| !value.is_null())
    {
        return markdown_required_mode();
    }
    // ADR #3: Snapshot and WAL replication operations touch server-side archive
    // and database paths directly, so they always require at least maintenance.
    if matches!(
        canonical,
        "snapshot_create"
            | "snapshot_inspect"
            | "snapshot_load"
            | "replication_status"
            | "replication_flush"
            | "replication_recover"
    ) {
        return base.max(PermissionMode::Maintenance);
    }
    // ADR #3: Server-side media reads require ENGRAM_MEDIA_BASE_DIR confinement;
    // without a configured media root they need maintenance mode across all
    // multimodal filesystem tools (uniform with memory_search_by_image).
    if matches!(
        canonical,
        "memory_search_by_image"
            | "memory_describe_image"
            | "memory_transcribe_audio"
            | "memory_process_video"
            | "memory_ingest_media"
            | "memory_upload_image"
    ) && !media_base_dir_configured()
    {
        return base.max(PermissionMode::Maintenance);
    }
    let writes = WRITE_FLAG_PARAMS
        .iter()
        .filter(|(tool, _)| *tool == canonical)
        .any(|(_, flag)| {
            params
                .get(*flag)
                .is_some_and(|value| !matches!(value, Value::Null | Value::Bool(false)))
        });
    if writes && base < PermissionMode::ScopedWrite {
        PermissionMode::ScopedWrite
    } else {
        base
    }
}

/// Whether `ENGRAM_MEDIA_BASE_DIR` confines server-side media reads.
fn media_base_dir_configured() -> bool {
    std::env::var("ENGRAM_MEDIA_BASE_DIR").is_ok_and(|root| !root.trim().is_empty())
}

fn permission_denial_for_call(
    tool_name: &str,
    params: &Value,
    current: PermissionMode,
) -> Option<Value> {
    let required = required_mode_for_call(tool_name, params);
    if current.allows(required) {
        return None;
    }
    record_permission_denied(PermissionDeniedReason::ModeInsufficient);
    Some(permission_denied(tool_name, current, required))
}

/// Denial of `tool_name` under `current`, or `None` when the mode allows it.
///
/// Fails closed: a tool the catalog does not know requires `admin`, exactly as
/// in [`required_mode_for_call`], so an unknown name is never waved through.
pub fn permission_denial_for_mode(tool_name: &str, current: PermissionMode) -> Option<Value> {
    let required = required_mode_for_call(tool_name, &Value::Null);
    if current.allows(required) {
        return None;
    }
    record_permission_denied(PermissionDeniedReason::ModeInsufficient);
    Some(permission_denied(tool_name, current, required))
}

pub fn permission_denial_from_env(tool_name: &str) -> Option<Value> {
    permission_denial_from_env_for_call(tool_name, &Value::Null)
}

fn permission_denial_from_env_for_call(tool_name: &str, params: &Value) -> Option<Value> {
    match check_environment_mode(required_mode_for_call(tool_name, params)) {
        Ok(()) => None,
        Err(ModeDenial::InvalidConfiguration(raw)) => {
            Some(invalid_permission_mode(tool_name, &raw))
        }
        Err(ModeDenial::Insufficient { current, required }) => {
            Some(permission_denied(tool_name, current, required))
        }
    }
}

/// Returns the active permission mode configured in the process environment, if any.
pub fn active_permission_mode() -> Option<PermissionMode> {
    std::env::var(MODE_ENV)
        .ok()
        .and_then(|raw| PermissionMode::parse(&raw))
}

/// Whether the caller permits optional memory writes (e.g. access tracking
/// and lifecycle hooks) as part of a request that may succeed without them.
/// A per-call mode can only narrow the environment and principal permissions.
pub fn allows_implicit_memory_write(
    params: &Value,
    principal: Option<&TransportPrincipal>,
) -> bool {
    let mode_allows_write = |raw: &str| {
        PermissionMode::parse(raw).is_some_and(|mode| mode.allows(PermissionMode::ScopedWrite))
    };
    if let Some(raw) = params
        .get("_permission_mode")
        .or_else(|| params.get("permission_mode"))
        .filter(|value| !value.is_null())
    {
        if !raw.as_str().is_some_and(mode_allows_write) {
            return false;
        }
    }
    let env_allows_write = match std::env::var(MODE_ENV) {
        Ok(raw) => raw.trim().is_empty() || mode_allows_write(&raw),
        Err(std::env::VarError::NotPresent) => true,
        Err(std::env::VarError::NotUnicode(_)) => false,
    };
    env_allows_write
        && principal.is_none_or(|p| principal_allows_mode(p, PermissionMode::ScopedWrite))
}

/// Inspect permission modes and tool requirements report (RFC 0010).
pub fn permission_mode_status_report(target_tool: Option<&str>) -> Value {
    status_report_for(active_permission_mode(), target_tool)
}

fn status_report_for(active: Option<PermissionMode>, target_tool: Option<&str>) -> Value {
    let active_str = active.map(|m| m.as_str()).unwrap_or("unconstrained");

    if let Some(tool) = target_tool {
        let req = required_mode(tool).map(|_| required_mode_for_call(tool, &Value::Null));
        let allowed = match (active, req) {
            (Some(act), Some(r)) => act.allows(r),
            (None, _) => true,
            _ => false,
        };
        let mut report = json!({
            "active_mode": active_str,
            "configured_via": if active.is_some() { "env" } else { "default_unconstrained" },
            "tool": tool,
            "required_mode": req.map(|r| r.as_str()),
            "allowed": allowed
        });
        // `required_mode`/`allowed` describe a call without write flags. A call
        // that sets one is enforced at `scoped_write` or above, so report that
        // too (additive fields; the existing ones keep their meaning).
        let flags = write_flag_params(tool);
        if !flags.is_empty() {
            let escalated = required_mode_for_call(tool, &flag_probe(&flags));
            report["write_flag_params"] = json!(flags);
            report["required_mode_with_write_flags"] = json!(escalated.as_str());
            report["allowed_with_write_flags"] =
                json!(active.is_none_or(|act| act.allows(escalated)));
        }
        report
    } else {
        let all_tools = TOOL_DEFINITIONS.len();
        let allowed_count = if let Some(act) = active {
            TOOL_DEFINITIONS
                .iter()
                .filter(|t| {
                    required_mode(t.name)
                        .map(|_| required_mode_for_call(t.name, &Value::Null))
                        .map(|r| act.allows(r))
                        .unwrap_or(false)
                })
                .count()
        } else {
            all_tools
        };

        json!({
            "active_mode": active_str,
            "configured_via": if active.is_some() { "env" } else { "default_unconstrained" },
            "modes_hierarchy": ["read_only", "scoped_write", "maintenance", "admin"],
            "total_tools_count": all_tools,
            "allowed_tools_count": allowed_count
        })
    }
}

fn permission_denied(tool_name: &str, current: PermissionMode, required: PermissionMode) -> Value {
    crate::mcp::error::ToolError::permission_denied(tool_name, current.as_str(), required.as_str())
        .into_value()
}

/// Conservative denial for a workspace-restricted principal calling a tool that
/// a workspace claim cannot scope. Same envelope as other permission denials;
/// `details.reason` distinguishes it from a permission-mode mismatch.
fn workspace_unscoped_tool_denied(tool_name: &str, principal: &TransportPrincipal) -> Value {
    record_permission_denied(PermissionDeniedReason::ToolNotWorkspaceScoped);
    crate::mcp::error::ToolError::permission_denied(
        tool_name,
        principal_permission_mode(&principal.auth_context().permissions).as_str(),
        required_mode(tool_name)
            .unwrap_or(PermissionMode::Admin)
            .as_str(),
    )
    .with_details(json!({"reason": "tool_not_workspace_scoped"}))
    .into_value()
}

pub fn permission_denial_for_principal(
    tool_name: &str,
    principal: &TransportPrincipal,
    requested_workspace: Option<&str>,
) -> Option<Value> {
    principal_denial_for_call(tool_name, &Value::Null, principal, requested_workspace)
}

/// Resolve and authorize the effective optional workspace consumed by a handler.
///
/// Ensures that the workspace actually executed by the handler (including `None`
/// meaning all-workspaces) is explicitly authorized for `principal`, preventing
/// authorization bypasses where an alternative field (e.g. `filters.workspace`)
/// passed dispatcher pre-checks while the handler fell back to all workspaces.
pub(crate) fn authorize_effective_workspace(
    tool_name: &str,
    params: &Value,
    principal: Option<&TransportPrincipal>,
    field_name: &str,
) -> std::result::Result<Option<String>, Value> {
    let normalized = match params.get(field_name) {
        None | Some(Value::Null) => None,
        Some(Value::String(ws)) => match crate::types::normalize_workspace(ws) {
            Ok(norm) => Some(norm),
            Err(e) => return Err(json!({"error": format!("Invalid {field_name}: {e}")})),
        },
        Some(_) => return Err(json!({"error": format!("{field_name} must be a string")})),
    };
    if let Some(p) = principal {
        if normalized.is_none()
            && matches!(p, crate::auth::TransportPrincipal::AnonymousLoopback(_))
        {
            return Err(workspace_claim_denied(tool_name, p));
        }
        if let Some(denial) = principal_denial_for_call(tool_name, params, p, normalized.as_deref())
        {
            return Err(denial);
        }
    }
    Ok(normalized)
}

/// Resolve and authorize an effective workspace that defaults to `"default"` when omitted.
pub(crate) fn authorize_defaulted_workspace(
    tool_name: &str,
    params: &Value,
    principal: Option<&TransportPrincipal>,
    field_name: &str,
) -> std::result::Result<String, Value> {
    let effective = match params.get(field_name) {
        None | Some(Value::Null) => "default".to_string(),
        Some(Value::String(ws)) => match crate::types::normalize_workspace(ws) {
            Ok(norm) => norm,
            Err(e) => return Err(json!({"error": format!("Invalid {field_name}: {e}")})),
        },
        Some(_) => return Err(json!({"error": format!("{field_name} must be a string")})),
    };
    if let Some(p) = principal {
        if let Some(denial) = principal_denial_for_call(tool_name, params, p, Some(&effective)) {
            return Err(denial);
        }
    }
    Ok(effective)
}

fn principal_denial_for_call(
    tool_name: &str,
    params: &Value,
    principal: &TransportPrincipal,
    requested_workspace: Option<&str>,
) -> Option<Value> {
    let required = required_mode_for_call(tool_name, params);
    let current = principal_permission_mode(&principal.auth_context().permissions);
    let workspace_allowed = match requested_workspace {
        Some(raw) => crate::types::normalize_workspace(raw)
            .map(|normalized| principal.allows_workspace(Some(&normalized)))
            .unwrap_or(false),
        None => principal.allows_workspace(None),
    };
    if !workspace_allowed || !principal_allows_mode(principal, required) {
        record_permission_denied(if workspace_allowed {
            PermissionDeniedReason::ModeInsufficient
        } else {
            PermissionDeniedReason::WorkspaceNotAllowed
        });
        return Some(permission_denied(tool_name, current, required));
    }
    None
}

pub fn extract_requested_scopes(params: &Value) -> Vec<&str> {
    let mut scopes = Vec::new();
    collect_requested_scopes(params, &mut scopes);
    scopes
}

fn collect_requested_scopes<'a>(value: &'a Value, scopes: &mut Vec<&'a str>) {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if matches!(key.as_str(), "scope" | "scope_path") {
                    if let Some(s) = child.as_str() {
                        if !s.trim().is_empty() {
                            scopes.push(s);
                        }
                    } else if let Some(arr) = child.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                if !s.trim().is_empty() {
                                    scopes.push(s);
                                }
                            }
                        }
                    }
                } else {
                    collect_requested_scopes(child, scopes);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_requested_scopes(item, scopes);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Sentinel user IDs of `UserId::system()` and `UserId::anonymous()`. They
/// name a transport, never an agent that can hold scope grants.
const RESERVED_AGENT_IDS: [&str; 2] = ["system", "anonymous"];

/// Identity whose scope grants authorize a call.
///
/// A stored token is bound to its own verified user ID and never falls back to
/// a caller-supplied `agent_id`. A blank, padded or reserved stored-token ID
/// yields `None`, which must fail closed (see [`requires_agent_identity`]).
/// Only local transports (stdio, anonymous loopback) and the admin process
/// bearer name their agent in the request.
pub fn extract_agent_id<'a>(
    params: &'a Value,
    principal: Option<&'a TransportPrincipal>,
) -> Option<&'a str> {
    match principal {
        Some(TransportPrincipal::StoredToken(context)) => {
            let user_id = context.user_id.as_str();
            let usable = !user_id.trim().is_empty()
                && user_id.trim() == user_id
                && !RESERVED_AGENT_IDS.contains(&user_id);
            usable.then_some(user_id)
        }
        Some(TransportPrincipal::ProcessBearer(_) | TransportPrincipal::AnonymousLoopback(_))
        | None => params
            .get("agent_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty()),
    }
}

/// Whether a call without an agent identity must be denied instead of being
/// treated as unscoped: true only for a non-admin stored token, whose identity
/// cannot be replaced by a supplied `agent_id`. Local callers keep their
/// owner semantics and administrators bypass scope grants.
pub fn requires_agent_identity(principal: &TransportPrincipal) -> bool {
    matches!(
        principal,
        TransportPrincipal::StoredToken(context) if !context.permissions.is_admin()
    )
}

pub fn required_scope_permission(tool_name: &str) -> &'static str {
    if ADMIN_TOOLS.contains(&tool_name) {
        return "admin";
    }
    match required_mode(tool_name) {
        Some(PermissionMode::Admin) | Some(PermissionMode::Maintenance) => "admin",
        Some(PermissionMode::ScopedWrite) => "write",
        Some(PermissionMode::ReadOnly) | None => "read",
    }
}

pub fn check_scope_authorization(
    conn: &rusqlite::Connection,
    tool_name: &str,
    params: &Value,
    principal: Option<&TransportPrincipal>,
) -> Option<Value> {
    let check = ScopeGrantCheck::for_call(tool_name, params, principal)?;
    check
        .identity_denial()
        .or_else(|| scope_lookup_denial(tool_name, check.verify(conn)))
}

struct ScopeGrantCheck<'a> {
    tool_name: &'a str,
    principal: Option<&'a TransportPrincipal>,
    /// `None` only for a non-admin stored token without a usable identity.
    agent_id: Option<&'a str>,
    scopes: Vec<&'a str>,
    required_permission: &'static str,
}

impl<'a> ScopeGrantCheck<'a> {
    fn for_call(
        tool_name: &'a str,
        params: &'a Value,
        principal: Option<&'a TransportPrincipal>,
    ) -> Option<Self> {
        // Admins bypass granular scope grant checks
        if principal
            .map(|p| p.auth_context().permissions.is_admin())
            .unwrap_or(false)
        {
            return None;
        }

        let scopes = extract_requested_scopes(params);
        if scopes.is_empty() {
            return None;
        }
        let agent_id = extract_agent_id(params, principal);
        // Without an agent a local call stays unscoped; a stored token must
        // prove its own identity and is refused by `identity_denial`.
        if agent_id.is_none() && !principal.is_some_and(requires_agent_identity) {
            return None;
        }
        // A read grant is not enough for sync_state's optional mutation.
        let required_permission = if tool_name == "sync_state"
            && required_mode_for_call(tool_name, params) == PermissionMode::ScopedWrite
        {
            "write"
        } else {
            required_scope_permission(tool_name)
        };
        Some(Self {
            tool_name,
            principal,
            agent_id,
            scopes,
            required_permission,
        })
    }

    /// A stored token without its own identity holds no grant, so it is
    /// refused before grant storage is consulted; the supplied `agent_id` is
    /// neither used nor echoed.
    fn identity_denial(&self) -> Option<Value> {
        if self.agent_id.is_some() {
            return None;
        }
        record_permission_denied(PermissionDeniedReason::ScopeGrantMissing);
        let required_perm = self.required_permission;
        Some(self.denial(json!({
            "scope": self.scopes.first().copied().unwrap_or_default(),
            "required_permission": required_perm,
            "reason": format!("Stored token has no agent identity with '{required_perm}' scope grants")
        })))
    }

    fn verify(self, conn: &rusqlite::Connection) -> crate::error::Result<Option<Value>> {
        let Some(agent_id) = self.agent_id else {
            return Ok(self.identity_denial());
        };
        let required_perm = self.required_permission;
        for scope in &self.scopes {
            if !crate::storage::scope_grants::check_scope_access(
                conn,
                agent_id,
                scope,
                required_perm,
            )? {
                record_permission_denied(PermissionDeniedReason::ScopeGrantMissing);
                return Ok(Some(self.denial(json!({
                    "agent_id": agent_id,
                    "scope": scope,
                    "required_permission": required_perm,
                    "reason": format!("Agent '{agent_id}' does not have '{required_perm}' access to scope '{scope}'")
                }))));
            }
        }

        Ok(None)
    }

    fn denial(&self, details: Value) -> Value {
        let current_mode = self
            .principal
            .map(|p| principal_permission_mode(&p.auth_context().permissions).as_str())
            .unwrap_or("unauthorized_scope");
        crate::mcp::error::ToolError::permission_denied(
            self.tool_name,
            current_mode,
            self.required_permission,
        )
        .with_details(details)
        .into_value()
    }
}

fn scope_lookup_denial(
    tool_name: &str,
    result: crate::error::Result<Option<Value>>,
) -> Option<Value> {
    result.unwrap_or_else(|_| {
        record_permission_denied(PermissionDeniedReason::AuthorizationCheckFailed);
        tracing::warn!(
            tool = crate::mcp::log_labels::known_tool(tool_name),
            reason = "scope_grant_lookup_failed",
            "scope authorization check failed; denying"
        );
        Some(
            crate::mcp::error::ToolError::internal("scope authorization check failed").into_value(),
        )
    })
}

/// Preliminary transport check. With no connection it only applies the shared
/// static policy; it does not authorize execution. The dispatcher is responsible
/// for checking all required grants and the per-call `_permission_mode` /
/// `permission_mode` self-restriction (RFC 0010). Self-restriction denials stay
/// in the tool result (HTTP 200) rather than becoming transport-level errors.
pub fn check_transport_authorization(
    conn: Option<&rusqlite::Connection>,
    tool_name: &str,
    arguments: &Value,
    principal: Option<&TransportPrincipal>,
) -> Option<Value> {
    let has_override = arguments.as_object().is_some_and(|args| {
        args.contains_key("_permission_mode") || args.contains_key("permission_mode")
    });
    if !has_override {
        return check_tool_authorization(conn, tool_name, arguments, principal);
    }
    let mut without_override = arguments.clone();
    if let Some(args) = without_override.as_object_mut() {
        args.remove("_permission_mode");
        args.remove("permission_mode");
    }
    check_tool_authorization(conn, tool_name, &without_override, principal)
}

/// Check per-call and environment modes, principal and workspace policies, and
/// (with a connection) hierarchical scope grants. Passing `None` for the
/// connection is only a preliminary static check, never an execution verdict.
pub fn check_tool_authorization(
    conn: Option<&rusqlite::Connection>,
    tool_name: &str,
    params: &Value,
    principal: Option<&TransportPrincipal>,
) -> Option<Value> {
    check_static_authorization(tool_name, params, principal)
        .or_else(|| check_scope_authorization(conn?, tool_name, params, principal))
}

/// Check the shared static policy and verify all required scope grants before
/// dispatch. Calls not requiring grants do not consult grant storage.
pub(crate) fn check_dispatch_authorization(
    storage: &crate::storage::Storage,
    tool_name: &str,
    params: &Value,
    principal: Option<&TransportPrincipal>,
) -> Option<Value> {
    check_dispatch_authorization_with(tool_name, params, principal, |check| {
        storage.with_connection(|conn| check.verify(conn))
    })
}

fn check_dispatch_authorization_with<'a>(
    tool_name: &'a str,
    params: &'a Value,
    principal: Option<&'a TransportPrincipal>,
    read_grants: impl FnOnce(ScopeGrantCheck<'a>) -> crate::error::Result<Option<Value>>,
) -> Option<Value> {
    check_static_authorization(tool_name, params, principal).or_else(|| {
        let check = ScopeGrantCheck::for_call(tool_name, params, principal)?;
        check
            .identity_denial()
            .or_else(|| scope_lookup_denial(tool_name, read_grants(check)))
    })
}

fn check_static_authorization(
    tool_name: &str,
    params: &Value,
    principal: Option<&TransportPrincipal>,
) -> Option<Value> {
    // Denominator for the permission-denied alert rule.
    crate::observability::record_authorization_check();

    // 0. Per-call explicit permission mode override (RFC 0010 per-request override)
    if let Some(mode_str) = params
        .get("_permission_mode")
        .or_else(|| params.get("permission_mode"))
        .and_then(|v| v.as_str())
    {
        if let Some(mode) = PermissionMode::parse(mode_str) {
            if let Some(denial) = permission_denial_for_call(tool_name, params, mode) {
                return Some(denial);
            }
        }
    }

    // 1. Env-level permission mode
    if let Some(denial) = permission_denial_from_env_for_call(tool_name, params) {
        return Some(denial);
    }

    // 2. Principal workspace & permission mode
    let metadata_only = crate::mcp::workspace_guard::is_catalog_metadata_tool(tool_name);
    if let Some(p) = principal.filter(|_| metadata_only) {
        // Catalog metadata carries no workspace data: only the mode applies.
        let required = required_mode_for_call(tool_name, params);
        if !principal_allows_mode(p, required) {
            record_permission_denied(PermissionDeniedReason::ModeInsufficient);
            return Some(permission_denied(
                tool_name,
                principal_permission_mode(&p.auth_context().permissions),
                required,
            ));
        }
    } else if let Some(p) = principal {
        if requests_all_workspaces(params) && !allows_all_workspaces(p) {
            record_permission_denied(PermissionDeniedReason::GlobalScopeRequested);
            return Some(permission_denied(
                tool_name,
                principal_permission_mode(&p.auth_context().permissions),
                PermissionMode::Admin,
            ));
        }

        // A workspace claim only scopes tools that accept a workspace argument
        // or that are limited to verified memory IDs (see `workspace_guard`).
        if !allows_all_workspaces(p)
            && !crate::mcp::workspace_guard::tool_honors_workspace_claim(tool_name)
        {
            return Some(workspace_unscoped_tool_denied(tool_name, p));
        }

        if !allows_all_workspaces(p)
            && has_disallowed_workspace_claim_or_filter(tool_name, params, p)
        {
            record_permission_denied(PermissionDeniedReason::WorkspaceNotAllowed);
            return Some(permission_denied(
                tool_name,
                principal_permission_mode(&p.auth_context().permissions),
                required_mode_for_call(tool_name, params),
            ));
        }

        let workspaces = requested_workspaces(tool_name, params);
        if workspaces.is_empty() {
            if matches!(p, crate::auth::TransportPrincipal::AnonymousLoopback(_)) {
                record_permission_denied(PermissionDeniedReason::WorkspaceClaimMissing);
                return Some(permission_denied(
                    tool_name,
                    principal_permission_mode(&p.auth_context().permissions),
                    required_mode_for_call(tool_name, params),
                ));
            }
            if let Some(denial) = principal_denial_for_call(tool_name, params, p, None) {
                return Some(denial);
            }
        } else {
            for ws in workspaces {
                if let Some(denial) = principal_denial_for_call(tool_name, params, p, Some(ws)) {
                    return Some(denial);
                }
            }
        }
    }

    None
}

/// Split a `tools/call` params envelope (`{"name", "arguments"}`) into the tool
/// name and its bare arguments. Missing arguments yield `Value::Null`.
///
/// Transports call this exactly once, at the boundary, and hand everything
/// downstream (this module, the dispatcher, handlers) the bare arguments plus
/// the tool name. Nothing below the transport unwraps again, so a `name` or
/// `arguments` key inside real arguments is plain data, never an envelope.
pub fn tool_call_parts(envelope: &Value) -> Option<(&str, &Value)> {
    static NO_ARGUMENTS: Value = Value::Null;
    let name = envelope.get("name")?.as_str()?;
    Some((name, envelope.get("arguments").unwrap_or(&NO_ARGUMENTS)))
}

/// The bare arguments object a call's workspace claims live in.
///
/// `params` is always the bare tool arguments (see [`tool_call_parts`]); it is
/// never an envelope, so no key of it is interpreted as one.
fn argument_views(params: &Value) -> Vec<&serde_json::Map<String, Value>> {
    params.as_object().into_iter().collect()
}

/// Whether `tool_name` actually parses and enforces `filters.workspace`.
///
/// Only these context-assembly tools honor `filters.workspace`; for all other
/// tools a supplied `filters.workspace` is still validated against the
/// principal's allowed workspaces (so disallowed values are denied), but it
/// never satisfies the required workspace claim.
fn tool_honors_filters_workspace(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "memory_build_context" | "memory_get_injection_prompt" | "memory_prepare_context"
    )
}

/// Whether `tool_name` actually parses and enforces the plural `workspaces` array.
///
/// For all other tools, any supplied `workspaces` array is still validated
/// against the principal's allowed workspaces (so disallowed values are denied),
/// but it never satisfies the required workspace claim.
fn tool_honors_plural_workspaces(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "memory_search"
            | "memory_search_compact"
            | "memory_list"
            | "memory_build_context"
            | "memory_get_injection_prompt"
            | "memory_prepare_context"
    )
}

/// Every workspace `params` claims for `tool_name`: the top-level `workspace`,
/// `workspaces` (only for tools that enforce plural workspace filtering),
/// `filters.workspace` (only for tools that honor it), and the `workspace` of
/// each item of the tool's batch arrays (see
/// [`workspace_item_arrays`](crate::mcp::workspace_guard::workspace_item_arrays)).
pub(crate) fn requested_workspaces<'a>(tool_name: &str, params: &'a Value) -> Vec<&'a str> {
    let mut workspaces = Vec::new();
    for object in argument_views(params) {
        if let Some(Value::String(ws)) = object.get("workspace") {
            workspaces.push(ws.as_str());
        }
        if tool_honors_plural_workspaces(tool_name) {
            if let Some(Value::Array(items)) = object.get("workspaces") {
                if !items.is_empty() && items.iter().all(Value::is_string) {
                    for item in items {
                        if let Value::String(ws) = item {
                            workspaces.push(ws.as_str());
                        }
                    }
                }
            }
        }
        if tool_honors_filters_workspace(tool_name) {
            if let Some(filters) = object.get("filters").and_then(Value::as_object) {
                if let Some(Value::String(ws)) = filters.get("workspace") {
                    workspaces.push(ws.as_str());
                }
            }
        }
        for item in batch_items(tool_name, object) {
            if let Some(Value::String(ws)) = item.get("workspace") {
                workspaces.push(ws.as_str());
            }
        }
    }
    workspaces
}

/// Items of the tool's batch arrays (arrays whose items carry a `workspace`).
fn batch_items<'a>(
    tool_name: &str,
    object: &'a serde_json::Map<String, Value>,
) -> impl Iterator<Item = &'a Value> {
    crate::mcp::workspace_guard::workspace_item_arrays(tool_name)
        .iter()
        .filter_map(|key| object.get(key.as_str()).and_then(Value::as_array))
        .flatten()
}

/// Structured denial for a claim the principal may not make (malformed or
/// outside its workspaces) that a handler detected itself.
pub(crate) fn workspace_claim_denied(tool_name: &str, principal: &TransportPrincipal) -> Value {
    record_permission_denied(PermissionDeniedReason::WorkspaceNotAllowed);
    permission_denied(
        tool_name,
        principal_permission_mode(&principal.auth_context().permissions),
        required_mode_for_call(tool_name, &Value::Null),
    )
}

fn has_disallowed_workspace_claim_or_filter(
    tool_name: &str,
    params: &Value,
    principal: &TransportPrincipal,
) -> bool {
    argument_views(params)
        .into_iter()
        .any(|object| object_has_disallowed_workspace_claim(tool_name, object, principal))
}

fn object_has_disallowed_workspace_claim(
    tool_name: &str,
    object: &serde_json::Map<String, Value>,
    principal: &TransportPrincipal,
) -> bool {
    if let Some(ws) = object.get("workspace") {
        if !ws.is_null() && !ws.is_string() {
            return true;
        }
    }
    if let Some(wss) = object.get("workspaces") {
        match wss {
            Value::Null => {}
            Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_string) => {
                for item in items {
                    if let Value::String(raw) = item {
                        let allowed = crate::types::normalize_workspace(raw)
                            .map(|norm| principal.allows_workspace(Some(&norm)))
                            .unwrap_or(false);
                        if !allowed {
                            return true;
                        }
                    }
                }
            }
            _ => return true,
        }
    }
    if let Some(filters) = object.get("filters").and_then(Value::as_object) {
        if let Some(ws) = filters.get("workspace") {
            match ws {
                Value::Null => {}
                Value::String(raw) => {
                    let allowed = crate::types::normalize_workspace(raw)
                        .map(|norm| principal.allows_workspace(Some(&norm)))
                        .unwrap_or(false);
                    if !allowed {
                        return true;
                    }
                }
                _ => return true,
            }
        }
    }
    if let Some(filter) = object.get("filter") {
        if filter_has_disallowed_workspace(filter, principal) {
            return true;
        }
    }
    batch_items(tool_name, object).any(|item| {
        item.get("workspace")
            .is_some_and(|ws| !ws.is_null() && !ws.is_string())
    })
}

fn filter_has_disallowed_workspace(value: &Value, principal: &TransportPrincipal) -> bool {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if matches!(key.as_str(), "workspace" | "workspaces") {
                    if !workspace_filter_condition_allowed(child, principal) {
                        return true;
                    }
                } else if filter_has_disallowed_workspace(child, principal) {
                    return true;
                }
            }
            false
        }
        Value::Array(items) => items
            .iter()
            .any(|item| filter_has_disallowed_workspace(item, principal)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

fn workspace_filter_condition_allowed(value: &Value, principal: &TransportPrincipal) -> bool {
    let check_str = |raw: &str| -> bool {
        crate::types::normalize_workspace(raw)
            .map(|norm| principal.allows_workspace(Some(&norm)))
            .unwrap_or(false)
    };
    match value {
        Value::String(ws) => check_str(ws),
        Value::Object(ops) => {
            !ops.is_empty()
                && ops.iter().all(|(op, operand)| match op.as_str() {
                    "eq" => operand.as_str().is_some_and(check_str),
                    "in" => operand.as_array().is_some_and(|arr| {
                        !arr.is_empty() && arr.iter().all(|v| v.as_str().is_some_and(check_str))
                    }),
                    _ => false,
                })
        }
        _ => false,
    }
}

pub(crate) fn requests_all_workspaces(params: &Value) -> bool {
    match params {
        Value::Object(object) => object.iter().any(|(key, value)| {
            (key == "global" && value.as_bool() == Some(true)) || requests_all_workspaces(value)
        }),
        Value::Array(items) => items.iter().any(requests_all_workspaces),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

fn invalid_permission_mode(tool_name: &str, raw: &str) -> Value {
    json!({
        "error": {
            "code": "invalid_permission_mode",
            "tool": tool_name,
            "current_mode": raw,
            "required_mode": null,
            "message": format!("{MODE_ENV} must be one of read_only, scoped_write, maintenance, admin"),
            "audit_id": null
        }
    })
}

#[cfg(test)]
pub(crate) static MEDIA_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{TokenClaims, UserId};
    use chrono::Utc;

    fn principal(namespace: Option<&str>, permissions: PermissionSet) -> TransportPrincipal {
        TransportPrincipal::from_token_claims(TokenClaims {
            user_id: UserId::from_string("user-1"),
            key_id: "key-1".to_string(),
            permissions,
            namespace: namespace.map(str::to_string),
            issued_at: Utc::now(),
            expires_at: None,
        })
        .unwrap()
    }

    #[test]
    fn classifies_representative_tools() {
        assert_eq!(required_mode("memory_get"), Some(PermissionMode::ReadOnly));
        assert_eq!(
            required_mode("memory_create"),
            Some(PermissionMode::ScopedWrite)
        );
        assert_eq!(
            required_mode("lifecycle_run"),
            Some(PermissionMode::Maintenance)
        );
        assert_eq!(required_mode("memory_delete"), Some(PermissionMode::Admin));
        assert_eq!(required_mode("nonexistent_tool"), None);
    }

    #[test]
    fn read_only_mode_denies_admin_tool_with_structured_error() {
        let denial = permission_denial_for_mode("memory_delete", PermissionMode::ReadOnly).unwrap();
        assert_eq!(denial["error"]["code"], "permission_denied");
        assert_eq!(denial["error"]["tool"], "memory_delete");
        assert_eq!(denial["error"]["current_mode"], "read_only");
        assert_eq!(denial["error"]["required_mode"], "admin");
    }

    #[test]
    fn unknown_tool_fails_closed_below_admin_mode() {
        for mode in [
            PermissionMode::ReadOnly,
            PermissionMode::ScopedWrite,
            PermissionMode::Maintenance,
        ] {
            let denial = permission_denial_for_mode("no_such_tool", mode)
                .unwrap_or_else(|| panic!("unknown tool allowed in {mode:?} mode"));
            assert_eq!(denial["error"]["code"], "permission_denied");
            assert_eq!(denial["error"]["required_mode"], "admin");
        }
        assert!(permission_denial_for_mode("no_such_tool", PermissionMode::Admin).is_none());
    }

    #[test]
    fn dispatch_aliases_are_classified_like_their_canonical_tool() {
        for (alias, canonical) in DISPATCH_ALIASES {
            for mode in [PermissionMode::ReadOnly, PermissionMode::ScopedWrite] {
                assert_eq!(
                    permission_denial_for_mode(alias, mode).is_some(),
                    permission_denial_for_mode(canonical, mode).is_some(),
                    "{alias} must be classified like {canonical} in {mode:?} mode"
                );
            }
        }
    }

    #[test]
    fn read_only_mode_allows_read_only_tool() {
        let denial = permission_denial_for_mode("memory_get", PermissionMode::ReadOnly);
        assert!(denial.is_none());
    }

    #[test]
    fn read_only_process_ceiling_disables_implicit_writes() {
        // Isolate environment configuration from the other concurrently running tests.
        const CHILD: &str = "ENGRAM_IMPLICIT_WRITE_MODE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let writer = alpha_writer();
            assert!(!allows_implicit_memory_write(&Value::Null, None));
            assert!(!allows_implicit_memory_write(
                &json!({"_permission_mode": "admin"}),
                Some(&writer)
            ));
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mcp::permission::tests::read_only_process_ceiling_disables_implicit_writes",
            ])
            .env(CHILD, "1")
            .env(MODE_ENV, "read_only")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn scoped_write_mode_denies_maintenance_tool() {
        let denial =
            permission_denial_for_mode("lifecycle_run", PermissionMode::ScopedWrite).unwrap();
        assert_eq!(denial["error"]["code"], "permission_denied");
        assert_eq!(denial["error"]["required_mode"], "maintenance");
    }

    #[test]
    fn stored_scope_allows_read_tool() {
        let principal = principal(Some("alpha"), PermissionSet::read_only());

        let denial = permission_denial_for_principal("memory_get", &principal, Some("alpha"));

        assert!(denial.is_none());
    }

    #[test]
    fn stored_scope_denies_write_tool() {
        let principal = principal(Some("alpha"), PermissionSet::read_only());

        let denial =
            permission_denial_for_principal("memory_create", &principal, Some("alpha")).unwrap();

        assert_eq!(denial["error"]["code"], "permission_denied");
        assert_eq!(denial["error"]["required_mode"], "scoped_write");
    }

    #[test]
    fn stored_scope_denies_workspace_mismatch() {
        let principal = principal(Some("alpha"), PermissionSet::standard_user());

        let denial =
            permission_denial_for_principal("memory_create", &principal, Some("beta")).unwrap();

        assert_eq!(denial["error"]["code"], "permission_denied");
        assert_eq!(denial["error"]["current_mode"], "scoped_write");
    }

    #[test]
    fn anonymous_loopback_allows_only_read_default_workspace() {
        let principal = TransportPrincipal::anonymous_loopback();

        let allowed = permission_denial_for_principal("memory_get", &principal, Some("default"));
        let denied = permission_denial_for_principal("memory_create", &principal, Some("default"));
        let private = permission_denial_for_principal("memory_get", &principal, Some("private"));

        assert!(allowed.is_none());
        assert!(denied.is_some());
        assert!(private.is_some());
    }

    #[test]
    fn palace_visualize_with_output_path_is_a_filesystem_write() {
        let render_only = json!({"workspace": "default"});
        let save = json!({"workspace": "default", "output_path": "/tmp/palace.html"});

        assert_eq!(
            required_mode_for_call("palace_visualize", &render_only),
            PermissionMode::ReadOnly
        );
        // scoped_write inside ENGRAM_EXPORT_BASE_DIR, maintenance otherwise.
        assert!(required_mode_for_call("palace_visualize", &save) >= PermissionMode::ScopedWrite);
        assert_eq!(
            required_mode_for_call("palace_visualize", &json!({"output_path": null})),
            PermissionMode::ReadOnly
        );

        let anonymous = TransportPrincipal::anonymous_loopback();
        assert!(
            check_tool_authorization(None, "palace_visualize", &render_only, Some(&anonymous))
                .is_none()
        );
        assert!(
            check_tool_authorization(None, "palace_visualize", &save, Some(&anonymous)).is_some()
        );
    }

    #[test]
    fn principal_denial_helper_allows_read_and_denies_write() {
        let principal = principal(Some("alpha"), PermissionSet::read_only());

        let allowed = permission_denial_for_principal("memory_get", &principal, Some("alpha"));
        let denied = permission_denial_for_principal("memory_create", &principal, Some("alpha"));

        assert!(allowed.is_none());
        assert!(denied.is_some());
    }

    fn alpha_writer() -> TransportPrincipal {
        principal(Some("alpha"), PermissionSet::standard_user())
    }

    #[test]
    fn dispatch_authorization_denies_when_required_scope_grants_are_unavailable() {
        let writer = alpha_writer();
        let params = json!({"workspace": "alpha", "scope_path": "global/project:fixture"});
        let denial =
            check_dispatch_authorization_with("memory_list", &params, Some(&writer), |_| {
                Err(crate::error::EngramError::Storage(
                    "unavailable fixture".into(),
                ))
            })
            .expect("a required scope lookup must not authorize when unavailable");
        assert_eq!(denial["error"]["code"], "internal_error");
        assert_eq!(
            denial["error"]["message"],
            "scope authorization check failed"
        );
    }

    #[test]
    fn sync_state_advertises_mutation_and_keeps_unflagged_calls_read_only() {
        let tool = crate::mcp::tools::get_tool_definitions()
            .into_iter()
            .find(|tool| tool.name == "sync_state")
            .expect("sync_state is advertised");
        let wire_tool = serde_json::to_value(tool).unwrap();
        assert_ne!(wire_tool["annotations"]["readOnlyHint"], json!(true));

        let reader = principal(None, PermissionSet::read_only());
        let writer = principal(None, PermissionSet::standard_user());
        let args = json!({"agent_id": "agent-fixture"});
        let update = json!({"agent_id": "agent-fixture", "update_version": 0});
        assert_eq!(
            required_mode_for_call("sync_state", &args),
            PermissionMode::ReadOnly
        );
        assert_eq!(
            required_mode_for_call("sync_state", &update),
            PermissionMode::ScopedWrite
        );
        assert!(check_tool_authorization(None, "sync_state", &args, Some(&reader)).is_none());
        let denial = check_tool_authorization(None, "sync_state", &update, Some(&reader))
            .expect("update requires scoped_write");
        assert_eq!(denial["error"]["required_mode"], "scoped_write");
        assert!(check_tool_authorization(None, "sync_state", &update, Some(&writer)).is_none());
        let report = status_report_for(Some(PermissionMode::ReadOnly), Some("sync_state"));
        assert_eq!(report["allowed"], json!(true));
        assert_eq!(report["allowed_with_write_flags"], json!(false));
    }

    #[test]
    fn sync_state_write_requires_a_write_grant_when_a_scope_is_requested() {
        use crate::storage::scope_grants::grant_scope_access;
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let read = json!({"agent_id": "agent-fixture", "scope_path": "global/project:fixture"});
        let mut write = read.clone();
        write["update_version"] = json!(0);
        let grant = |mode| {
            storage
                .with_connection(|conn| {
                    grant_scope_access(conn, "agent-fixture", "global", mode, None)
                })
                .unwrap();
        };
        grant("read");
        assert!(check_dispatch_authorization(&storage, "sync_state", &read, None).is_none());
        let denial = check_dispatch_authorization(&storage, "sync_state", &write, None)
            .expect("read grant is insufficient for an update");
        assert_eq!(denial["error"]["details"]["required_permission"], "write");
        grant("write");
        assert!(check_dispatch_authorization(&storage, "sync_state", &write, None).is_none());
    }

    #[test]
    fn dispatch_authorization_skips_grant_storage_only_when_no_grant_is_required() {
        let writer = alpha_writer();
        let bearer =
            TransportPrincipal::from_process_bearer(Some("Bearer fixture"), "fixture").unwrap();
        let anonymous = TransportPrincipal::anonymous_loopback();
        let scoped = json!({"workspace": "default", "scope_path": "global/project:fixture"});
        let unscoped = json!({"workspace": "alpha"});
        for (params, principal) in [
            (&scoped, None), // stdio owner, not an identified agent
            (&scoped, Some(&bearer)),
            (&scoped, Some(&anonymous)),
            (&unscoped, Some(&writer)),
        ] {
            assert!(
                check_dispatch_authorization_with("memory_list", params, principal, |_| {
                    panic!("this call does not require a scope grant lookup")
                })
                .is_none()
            );
        }
    }

    #[test]
    fn dispatch_requires_a_verified_grant_and_does_not_write_if_the_lookup_fails() {
        use crate::mcp::handlers::dispatch;
        use crate::mcp::redaction_tests::{ctx_with, LeakyProvider};
        use crate::storage::scope_grants::grant_scope_access;
        use std::sync::Arc;

        let ctx = ctx_with(Arc::new(LeakyProvider { body: "unused" }))
            .with_principal(Some(alpha_writer()));
        let scoped = json!({
            "workspace": "alpha",
            "scope_path": "global/project:fixture",
            "content": "local test fixture",
            "defer_embedding": true
        });
        let denied = dispatch(&ctx, "memory_create", scoped.clone());
        assert_eq!(denied["error"]["code"], "permission_denied");

        ctx.storage
            .with_connection(|conn| {
                grant_scope_access(conn, "user-1", "global", "write", None)?;
                Ok(())
            })
            .unwrap();
        let created = dispatch(&ctx, "memory_create", scoped.clone());
        assert!(created["id"].is_number(), "{created}");

        ctx.storage
            .with_connection(|conn| {
                conn.execute_batch("DROP TABLE scope_grants")?;
                Ok(())
            })
            .unwrap();
        let mut unavailable = scoped;
        unavailable["content"] = json!("must not be persisted");
        let denied = dispatch(&ctx, "memory_create", unavailable);
        assert_eq!(denied["error"]["code"], "internal_error");
        assert_eq!(
            denied["error"]["message"],
            "scope authorization check failed"
        );
        let count: i64 = ctx
            .storage
            .with_connection(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))?)
            })
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn bare_arguments_with_name_and_arguments_keys_are_not_unwrapped() {
        // `name`/`arguments` inside real arguments are plain data: they are not
        // an envelope, so the nested object is neither read as claims nor able
        // to change which workspace the call targets.
        let p = alpha_writer();
        let args = json!({"workspace": "alpha", "name": "x", "arguments": {"workspace": "beta"}});
        assert_eq!(requested_workspaces("memory_list", &args), vec!["alpha"]);
        assert!(check_tool_authorization(None, "memory_list", &args, Some(&p)).is_none());

        // The top-level claim is the only one that counts: a foreign top-level
        // workspace is denied no matter what `arguments` holds.
        let foreign =
            json!({"workspace": "beta", "name": "x", "arguments": {"workspace": "alpha"}});
        assert_eq!(requested_workspaces("memory_list", &foreign), vec!["beta"]);
        assert!(check_tool_authorization(None, "memory_list", &foreign, Some(&p)).is_some());
    }

    #[test]
    fn write_flag_is_read_from_bare_arguments_only() {
        let nested = json!({"name": "x", "arguments": {"auto_apply": true}});
        assert_eq!(
            required_mode_for_call("memory_predict_links", &nested),
            required_mode("memory_predict_links").unwrap()
        );
        assert_eq!(
            required_mode_for_call("memory_predict_links", &json!({"auto_apply": true})),
            PermissionMode::ScopedWrite
        );
    }

    #[test]
    fn tool_call_parts_unwraps_the_envelope_exactly_once() {
        let envelope =
            json!({"name": "memory_list", "arguments": {"name": "inner", "arguments": {"a": 1}}});
        let (name, arguments) = tool_call_parts(&envelope).unwrap();
        assert_eq!(name, "memory_list");
        assert_eq!(arguments, &json!({"name": "inner", "arguments": {"a": 1}}));

        let no_arguments = json!({"name": "memory_list"});
        assert_eq!(tool_call_parts(&no_arguments).unwrap().1, &Value::Null);
        assert!(tool_call_parts(&json!({"arguments": {}})).is_none());
        assert!(tool_call_parts(&json!({"name": 7})).is_none());
    }

    #[test]
    fn status_report_reflects_write_flag_escalation() {
        // Under read_only the default call of a flagged tool is allowed, but the
        // call that sets the write flag is not: the report must say so.
        let report =
            status_report_for(Some(PermissionMode::ReadOnly), Some("memory_predict_links"));
        assert_eq!(report["required_mode"], "read_only");
        assert_eq!(report["allowed"], true);
        assert_eq!(report["write_flag_params"], json!(["auto_apply"]));
        assert_eq!(report["required_mode_with_write_flags"], "scoped_write");
        assert_eq!(report["allowed_with_write_flags"], false);

        // Aliases resolve like enforcement does.
        let alias = status_report_for(Some(PermissionMode::ReadOnly), Some("graph_predict_links"));
        assert_eq!(alias["required_mode_with_write_flags"], "scoped_write");
        assert_eq!(alias["allowed_with_write_flags"], false);

        // Once the mode permits writes, both agree.
        let writer = status_report_for(
            Some(PermissionMode::ScopedWrite),
            Some("memory_predict_links"),
        );
        assert_eq!(writer["allowed"], true);
        assert_eq!(writer["allowed_with_write_flags"], true);

        // Unconstrained process: nothing is denied.
        let open = status_report_for(None, Some("memory_predict_links"));
        assert_eq!(open["allowed_with_write_flags"], true);

        // `palace_visualize` surfaces `output_path` in `write_flag_params` and escalates
        // to `markdown_required_mode` (`maintenance` when ENGRAM_EXPORT_BASE_DIR is unset,
        // `scoped_write` when set).
        let palace_ro = status_report_for(Some(PermissionMode::ReadOnly), Some("palace_visualize"));
        assert_eq!(palace_ro["required_mode"], "read_only");
        assert_eq!(palace_ro["allowed"], true);
        assert_eq!(palace_ro["write_flag_params"], json!(["output_path"]));
        assert!(matches!(
            palace_ro["required_mode_with_write_flags"].as_str(),
            Some("maintenance" | "scoped_write")
        ));
        assert_eq!(palace_ro["allowed_with_write_flags"], false);
    }

    /// Run `body` with `ENGRAM_MEDIA_BASE_DIR` set to `value` (or removed),
    /// restoring the previous value afterwards.
    fn with_media_base_dir<T>(value: Option<&str>, body: impl FnOnce() -> T) -> T {
        let _guard = super::MEDIA_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os("ENGRAM_MEDIA_BASE_DIR");
        match value {
            Some(v) => std::env::set_var("ENGRAM_MEDIA_BASE_DIR", v),
            None => std::env::remove_var("ENGRAM_MEDIA_BASE_DIR"),
        }
        let out = body();
        match previous {
            Some(v) => std::env::set_var("ENGRAM_MEDIA_BASE_DIR", v),
            None => std::env::remove_var("ENGRAM_MEDIA_BASE_DIR"),
        }
        out
    }

    #[test]
    fn search_by_image_without_media_base_dir_requires_maintenance() {
        let params = json!({"image_path": "/etc/hosts"});
        for unset in [None, Some(""), Some("   ")] {
            with_media_base_dir(unset, || {
                assert_eq!(
                    required_mode_for_call("memory_search_by_image", &params),
                    PermissionMode::Maintenance,
                    "unconfined server path read must be elevated (base dir {unset:?})"
                );
                let denial = permission_denial_for_call(
                    "memory_search_by_image",
                    &params,
                    PermissionMode::ScopedWrite,
                )
                .expect("scoped_write must not read arbitrary server paths");
                assert_eq!(denial["error"]["code"], "permission_denied");
                assert_eq!(denial["error"]["required_mode"], "maintenance");
                assert!(permission_denial_for_call(
                    "memory_search_by_image",
                    &params,
                    PermissionMode::Maintenance
                )
                .is_none());
            });
        }
    }

    #[test]
    fn search_by_image_with_media_base_dir_stays_read_only() {
        with_media_base_dir(Some("/tmp"), || {
            let params = json!({"image_path": "/tmp/q.png"});
            assert_eq!(
                required_mode_for_call("memory_search_by_image", &params),
                PermissionMode::ReadOnly
            );
            assert!(permission_denial_for_call(
                "memory_search_by_image",
                &params,
                PermissionMode::ReadOnly
            )
            .is_none());
        });
    }

    #[test]
    fn other_read_only_tools_ignore_media_base_dir() {
        with_media_base_dir(None, || {
            assert_eq!(
                required_mode_for_call("memory_get", &Value::Null),
                PermissionMode::ReadOnly
            );
            assert_eq!(
                required_mode_for_call("memory_list_media", &Value::Null),
                PermissionMode::ReadOnly
            );
        });
    }

    #[test]
    fn status_report_without_write_flags_is_unchanged() {
        let report = status_report_for(Some(PermissionMode::ReadOnly), Some("memory_get"));
        assert_eq!(report["required_mode"], "read_only");
        assert_eq!(report["allowed"], true);
        assert!(report.get("write_flag_params").is_none());
        assert!(report.get("allowed_with_write_flags").is_none());
    }

    #[test]
    fn test_principal_overrides_params_agent_id() {
        use serde_json::json;
        // When a principal is present, params agent_id should be ignored
        let params = json!({"agent_id": "spoofed_agent"});

        let p = principal(None, PermissionSet::standard_user());

        let result = extract_agent_id(&params, Some(&p));
        assert_eq!(result, Some("user-1"));

        let result_none = extract_agent_id(&params, None);
        assert_eq!(result_none, Some("spoofed_agent"));
    }

    #[test]
    fn stored_token_without_agent_identity_never_borrows_a_supplied_agent_grant() {
        use crate::storage::scope_grants::grant_scope_access;
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        storage
            .with_connection(|conn| grant_scope_access(conn, "agent-b", "global", "write", None))
            .unwrap();
        let token = |user: &str, permissions| {
            TransportPrincipal::from_token_claims(TokenClaims {
                user_id: UserId::from_string(user),
                key_id: "key-fixture".to_string(),
                permissions,
                namespace: None,
                issued_at: Utc::now(),
                expires_at: None,
            })
            .unwrap()
        };
        let lookup = |params: &Value, principal: Option<&TransportPrincipal>| {
            check_dispatch_authorization(&storage, "memory_list", params, principal)
        };
        let scoped = json!({"scope_path": "global/project:fixture"});
        let spoofed = json!({"scope_path": "global/project:fixture", "agent_id": "agent-b"});
        for user in ["system", "anonymous", "", " "] {
            let reserved = token(user, PermissionSet::standard_user());
            let identified = extract_agent_id(&spoofed, Some(&reserved));
            assert_eq!(identified, None, "{user:?}");
            for params in [&scoped, &spoofed] {
                let denial = lookup(params, Some(&reserved)).expect("reserved identity");
                assert_eq!(denial["error"]["code"], "permission_denied", "{user:?}");
            }
            let admin = token(user, PermissionSet::admin());
            assert!(lookup(&spoofed, Some(&admin)).is_none(), "{user:?}");
        }
        // Local transports keep the supplied agent; a valid token keeps its own.
        let anonymous = TransportPrincipal::anonymous_loopback();
        let loopback = extract_agent_id(&spoofed, Some(&anonymous));
        assert_eq!(loopback, Some("agent-b"));
        assert_eq!(extract_agent_id(&spoofed, None), Some("agent-b"));
        assert!(lookup(&spoofed, None).is_none());
        assert!(lookup(&scoped, None).is_none());
        let agent_a = token("agent-a", PermissionSet::standard_user());
        assert_eq!(extract_agent_id(&spoofed, Some(&agent_a)), Some("agent-a"));
        assert!(lookup(&spoofed, Some(&agent_a)).is_some());
    }

    #[test]
    fn adr3_snapshot_replication_and_unconfined_multimodal_require_maintenance() {
        let _guard = MEDIA_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let prev = std::env::var_os("ENGRAM_MEDIA_BASE_DIR");
        std::env::remove_var("ENGRAM_MEDIA_BASE_DIR");

        for tool in [
            "snapshot_create",
            "snapshot_inspect",
            "snapshot_load",
            "replication_status",
            "replication_flush",
            "replication_recover",
            "memory_describe_image",
            "memory_transcribe_audio",
            "memory_process_video",
            "memory_ingest_media",
            "memory_upload_image",
            "memory_search_by_image",
        ] {
            let mode = required_mode_for_call(tool, &serde_json::json!({}));
            assert!(
                mode >= PermissionMode::Maintenance,
                "ADR #3: {tool} must require at least Maintenance mode when unconfined, got {mode:?}"
            );
        }

        match prev {
            Some(v) => std::env::set_var("ENGRAM_MEDIA_BASE_DIR", v),
            None => std::env::remove_var("ENGRAM_MEDIA_BASE_DIR"),
        }
    }
}
