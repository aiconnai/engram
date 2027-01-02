//! MCP Resource definitions and handlers for engram
//!
//! Implements the `resources/list` and `resources/read` MCP methods.
//! Resources expose engram data as addressable URIs that MCP clients can browse.
//!
//! Supported URI patterns:
//! - `engram://stats` — global storage statistics
//! - `engram://entities` — known entities (top 100 by mention count)
//! - `engram://memory/{id}` — a single memory by numeric ID
//! - `engram://workspace/{name}` — workspace statistics
//! - `engram://workspace/{name}/memories` — paginated memories in a workspace

use serde_json::{json, Value};

use crate::auth::{Permission, ResourceType, TransportPrincipal};
use crate::mcp::permission::allows_implicit_memory_write;
use crate::mcp::protocol::ResourceTemplate;
use crate::mcp::workspace_guard::{ensure_memory_access, is_workspace_restricted};
use crate::storage::queries::{
    get_memory, get_memory_readonly, get_stats, get_workspace_stats, list_memories,
};
use crate::storage::{entity_queries::list_entities, Storage};
use crate::types::ListOptions;

/// Return all resource URI templates that engram exposes.
///
/// These are returned to MCP clients via `resources/list`.
pub fn list_resources() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate {
            uri_template: "engram://stats".to_string(),
            name: "Global Statistics".to_string(),
            description: Some("Storage statistics across all workspaces".to_string()),
            mime_type: Some("application/json".to_string()),
        },
        ResourceTemplate {
            uri_template: "engram://entities".to_string(),
            name: "Entities".to_string(),
            description: Some(
                "Known entities extracted from memories (top 100 by mention count)".to_string(),
            ),
            mime_type: Some("application/json".to_string()),
        },
        ResourceTemplate {
            uri_template: "engram://memory/{id}".to_string(),
            name: "Memory".to_string(),
            description: Some("A single memory by numeric ID".to_string()),
            mime_type: Some("application/json".to_string()),
        },
        ResourceTemplate {
            uri_template: "engram://workspace/{name}".to_string(),
            name: "Workspace Statistics".to_string(),
            description: Some("Statistics for a named workspace".to_string()),
            mime_type: Some("application/json".to_string()),
        },
        ResourceTemplate {
            uri_template: "engram://workspace/{name}/memories".to_string(),
            name: "Workspace Memories".to_string(),
            description: Some(
                "Paginated memories in a workspace. Supports ?limit=N&offset=N query params."
                    .to_string(),
            ),
            mime_type: Some("application/json".to_string()),
        },
    ]
}

/// Read a resource by URI and return its JSON content.
///
/// Returns `Ok(Value)` on success, or `Err(String)` with a human-readable
/// error message that will be forwarded to the MCP client.
///
/// Supported URIs:
/// - `engram://stats`
/// - `engram://entities`
/// - `engram://memory/{id}`
/// - `engram://workspace/{name}`
/// - `engram://workspace/{name}/memories[?limit=N&offset=N]`
pub fn read_resource(storage: &Storage, uri: &str) -> Result<Value, String> {
    read_resource_as(storage, uri, None)
}

fn read_resource_inner(storage: &Storage, uri: &str, track_access: bool) -> Result<Value, String> {
    // Strip optional query string before routing
    let (path, query) = split_uri(uri);

    if path == "engram://stats" {
        read_stats(storage)
    } else if path == "engram://entities" {
        read_entities(storage)
    } else if let Some(rest) = path.strip_prefix("engram://memory/") {
        let id: i64 = rest
            .parse()
            .map_err(|_| format!("Invalid memory ID: {}", rest))?;
        read_memory(storage, id, None, track_access)
    } else if let Some(rest) = path.strip_prefix("engram://workspace/") {
        // Distinguish `workspace/{name}` from `workspace/{name}/memories`
        if let Some(name) = rest.strip_suffix("/memories") {
            read_workspace_memories(storage, name, query.as_deref())
        } else {
            read_workspace(storage, rest)
        }
    } else {
        Err(format!("Unknown resource URI: {}", uri))
    }
}

/// Read a resource on behalf of a transport principal.
///
/// Unrestricted principals and `None` (stdio owner) read like [`read_resource`].
/// A workspace-restricted principal may read only:
/// - `engram://memory/{id}` when the row's persisted workspace is allowed; a
///   foreign row fails exactly like a missing one, before access tracking;
/// - `engram://workspace/{name}[/memories]` when `name` is allowed.
///
/// Global resources (`stats`, `entities`) and unknown URIs are denied.
/// Access tracking requires permission for implicit writes.
pub fn read_resource_as(
    storage: &Storage,
    uri: &str,
    principal: Option<&TransportPrincipal>,
) -> Result<Value, String> {
    if let Some(p) = principal {
        if !p.has_permission(Permission::Read, ResourceType::Memory) {
            return Err(format!("Permission denied for resource URI: {uri}"));
        }
    }
    let track_access = allows_implicit_memory_write(&Value::Null, principal);
    let Some(principal) = principal.filter(|p| is_workspace_restricted(p)) else {
        return read_resource_inner(storage, uri, track_access);
    };
    let (path, _) = split_uri(uri);

    if let Some(rest) = path.strip_prefix("engram://memory/") {
        let id: i64 = rest
            .parse()
            .map_err(|_| format!("Invalid memory ID: {}", rest))?;
        return read_memory(storage, id, Some(principal), track_access);
    }
    if let Some(rest) = path.strip_prefix("engram://workspace/") {
        let name = rest.strip_suffix("/memories").unwrap_or(rest);
        if principal.allows_workspace(Some(name)) {
            return read_resource_inner(storage, uri, track_access);
        }
    }
    Err(format!("Permission denied for resource URI: {uri}"))
}

/// Authorize a resource URI for a transport principal without reading it.
///
/// Applies the same policy as [`read_resource_as`]: unrestricted principals and
/// `None` pass; a workspace-restricted principal passes only for an allowed
/// workspace resource or a memory whose persisted workspace is allowed.
fn authorize_resource_uri(
    storage: &Storage,
    uri: &str,
    principal: Option<&TransportPrincipal>,
) -> Result<(), String> {
    if let Some(p) = principal {
        if !p.has_permission(Permission::Read, ResourceType::Memory) {
            return Err(format!("Permission denied for resource URI: {uri}"));
        }
    }
    let Some(principal) = principal.filter(|p| is_workspace_restricted(p)) else {
        return Ok(());
    };
    let (path, _) = split_uri(uri);

    if let Some(rest) = path.strip_prefix("engram://memory/") {
        let id: i64 = rest
            .parse()
            .map_err(|_| format!("Invalid memory ID: {}", rest))?;
        return storage
            .with_connection(|conn| ensure_memory_access(conn, Some(principal), id))
            .map_err(|e| e.to_string());
    }
    if let Some(rest) = path.strip_prefix("engram://workspace/") {
        let name = rest.strip_suffix("/memories").unwrap_or(rest);
        if principal.allows_workspace(Some(name)) {
            return Ok(());
        }
    }
    Err(format!("Permission denied for resource URI: {uri}"))
}

/// Validate whether a given URI is a supported engram resource URI.
pub fn validate_resource_uri(uri: &str) -> bool {
    let (path, _) = split_uri(uri);
    if path == "engram://stats" || path == "engram://entities" {
        return true;
    }
    if let Some(rest) = path.strip_prefix("engram://memory/") {
        return rest.parse::<i64>().is_ok();
    }
    if let Some(rest) = path.strip_prefix("engram://workspace/") {
        if let Some(name) = rest.strip_suffix("/memories") {
            return !name.trim().is_empty();
        }
        return !rest.trim().is_empty();
    }
    false
}

/// Compute a stable per-principal isolation key for resource subscriptions (ADR #2).
fn subscription_owner_key(principal: Option<&TransportPrincipal>) -> String {
    match principal {
        None => "local:stdio".to_string(),
        Some(TransportPrincipal::ProcessBearer(ctx)) => format!(
            "bearer:{}:{}",
            ctx.user_id.as_str(),
            ctx.namespace.as_deref().unwrap_or("*")
        ),
        Some(TransportPrincipal::StoredToken(ctx)) => format!(
            "token:{}:{}",
            ctx.user_id.as_str(),
            ctx.namespace.as_deref().unwrap_or("*")
        ),
        Some(TransportPrincipal::AnonymousLoopback(_)) => "anonymous:loopback".to_string(),
    }
}

fn uri_matches_change(sub: &str, workspace: Option<&str>, memory_id: Option<i64>) -> bool {
    let (path, _) = split_uri(sub);

    if path == "engram://stats" || path == "engram://entities" {
        return true;
    }

    if let Some(target_id) = memory_id {
        if let Some(rest) = path.strip_prefix("engram://memory/") {
            if let Ok(id) = rest.parse::<i64>() {
                if id == target_id {
                    return true;
                }
            }
        }
    }

    if let Some(ws) = workspace {
        if let Some(rest) = path.strip_prefix("engram://workspace/") {
            let ws_name = rest.strip_suffix("/memories").unwrap_or(rest);
            if ws_name == ws {
                return true;
            }
        }
    }

    false
}

/// Thread-safe registry and matcher for active MCP resource subscriptions,
/// isolated per authenticated transport principal (ADR #2).
#[derive(Debug, Clone, Default)]
pub struct ResourceSubscriptionManager {
    subscriptions: std::sync::Arc<
        parking_lot::RwLock<std::collections::HashMap<String, std::collections::HashSet<String>>>,
    >,
}

impl ResourceSubscriptionManager {
    /// Create a new empty subscription manager.
    pub fn new() -> Self {
        Self {
            subscriptions: std::sync::Arc::new(parking_lot::RwLock::new(
                std::collections::HashMap::new(),
            )),
        }
    }

    /// Subscribe to a resource URI under the local stdio owner bucket.
    /// Returns `Ok(())` or `Err(String)` if URI is invalid.
    pub fn subscribe(&self, uri: &str) -> Result<(), String> {
        let uri = uri.trim();
        if !validate_resource_uri(uri) {
            return Err(format!("Invalid resource URI: {}", uri));
        }
        let mut subs = self.subscriptions.write();
        subs.entry(subscription_owner_key(None))
            .or_default()
            .insert(uri.to_string());
        Ok(())
    }

    /// Subscribe on behalf of a transport principal.
    ///
    /// Subscriptions are isolated per principal so one principal's
    /// subscribe/unsubscribe lifecycle never overwrites or removes another
    /// principal's subscriptions. A workspace-restricted principal may
    /// subscribe only to what [`read_resource_as`] lets it read; a foreign
    /// memory fails exactly like a missing one.
    pub fn subscribe_as(
        &self,
        storage: &Storage,
        uri: &str,
        principal: Option<&TransportPrincipal>,
    ) -> Result<(), String> {
        let uri = uri.trim();
        if !validate_resource_uri(uri) {
            return Err(format!("Invalid resource URI: {}", uri));
        }
        authorize_resource_uri(storage, uri, principal)?;
        let mut subs = self.subscriptions.write();
        subs.entry(subscription_owner_key(principal))
            .or_default()
            .insert(uri.to_string());
        Ok(())
    }

    /// Unsubscribe on behalf of a transport principal: a restricted principal
    /// cannot remove a subscription to a resource it could not subscribe to,
    /// and unsubscribing only removes entries owned by that principal.
    pub fn unsubscribe_as(
        &self,
        storage: &Storage,
        uri: &str,
        principal: Option<&TransportPrincipal>,
    ) -> Result<(), String> {
        let uri = uri.trim();
        authorize_resource_uri(storage, uri, principal)?;
        let owner = subscription_owner_key(principal);
        let mut subs = self.subscriptions.write();
        if let Some(bucket) = subs.get_mut(&owner) {
            bucket.remove(uri);
            if bucket.is_empty() {
                subs.remove(&owner);
            }
        }
        Ok(())
    }

    /// Unsubscribe from a resource URI under the local stdio owner bucket.
    pub fn unsubscribe(&self, uri: &str) -> Result<(), String> {
        let uri = uri.trim();
        let owner = subscription_owner_key(None);
        let mut subs = self.subscriptions.write();
        if let Some(bucket) = subs.get_mut(&owner) {
            bucket.remove(uri);
            if bucket.is_empty() {
                subs.remove(&owner);
            }
        }
        Ok(())
    }

    /// Check if any principal is currently subscribed to a specific URI.
    pub fn is_subscribed(&self, uri: &str) -> bool {
        let uri = uri.trim();
        self.subscriptions
            .read()
            .values()
            .any(|bucket| bucket.contains(uri))
    }

    /// Check if a specific principal is subscribed to `uri`.
    pub fn is_subscribed_as(&self, uri: &str, principal: Option<&TransportPrincipal>) -> bool {
        let uri = uri.trim();
        let owner = subscription_owner_key(principal);
        self.subscriptions
            .read()
            .get(&owner)
            .is_some_and(|bucket| bucket.contains(uri))
    }

    /// Count total active `(principal, uri)` subscriptions.
    pub fn count(&self) -> usize {
        self.subscriptions
            .read()
            .values()
            .map(std::collections::HashSet::len)
            .sum()
    }

    /// List all currently subscribed URIs across principals (deduplicated).
    pub fn subscribed_uris(&self) -> Vec<String> {
        let subs = self.subscriptions.read();
        let unique: std::collections::BTreeSet<String> = subs
            .values()
            .flat_map(|bucket| bucket.iter().cloned())
            .collect();
        unique.into_iter().collect()
    }

    /// Clear all subscriptions across all principals.
    pub fn clear(&self) {
        self.subscriptions.write().clear();
    }

    /// Given an optional workspace and/or memory ID that changed,
    /// compute all subscribed URIs (deduplicated) that should be invalidated.
    pub fn match_affected_uris(
        &self,
        workspace: Option<&str>,
        memory_id: Option<i64>,
    ) -> Vec<String> {
        let subs = self.subscriptions.read();
        if subs.is_empty() {
            return Vec::new();
        }

        let mut affected = std::collections::BTreeSet::new();
        for bucket in subs.values() {
            for sub in bucket {
                if uri_matches_change(sub, workspace, memory_id) {
                    affected.insert(sub.clone());
                }
            }
        }
        affected.into_iter().collect()
    }

    /// Compute affected URIs strictly for one authenticated principal.
    pub fn match_affected_uris_as(
        &self,
        workspace: Option<&str>,
        memory_id: Option<i64>,
        principal: Option<&TransportPrincipal>,
    ) -> Vec<String> {
        let owner = subscription_owner_key(principal);
        let subs = self.subscriptions.read();
        let Some(bucket) = subs.get(&owner) else {
            return Vec::new();
        };
        bucket
            .iter()
            .filter(|sub| uri_matches_change(sub, workspace, memory_id))
            .cloned()
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Split a URI into (path, query_string).
/// `engram://workspace/foo/memories?limit=10` → `("engram://workspace/foo/memories", Some("limit=10"))`
fn split_uri(uri: &str) -> (String, Option<String>) {
    match uri.find('?') {
        Some(pos) => (uri[..pos].to_string(), Some(uri[pos + 1..].to_string())),
        None => (uri.to_string(), None),
    }
}

/// Parse `limit` and `offset` from a query string of the form `key=value&key=value`.
fn parse_pagination(query: Option<&str>) -> (Option<i64>, Option<i64>) {
    let mut limit = None;
    let mut offset = None;

    if let Some(q) = query {
        for part in q.split('&') {
            if let Some((key, val)) = part.split_once('=') {
                match key {
                    "limit" => limit = val.parse().ok(),
                    "offset" => offset = val.parse().ok(),
                    _ => {}
                }
            }
        }
    }

    (limit, offset)
}

fn read_stats(storage: &Storage) -> Result<Value, String> {
    storage
        .with_connection(|conn| {
            let stats = get_stats(conn)?;
            Ok(json!(stats))
        })
        .map_err(|e| e.to_string())
}

fn read_entities(storage: &Storage) -> Result<Value, String> {
    storage
        .with_connection(|conn| {
            let entities = list_entities(conn, None, 100, 0)?;
            Ok(json!({
                "count": entities.len(),
                "entities": entities,
            }))
        })
        .map_err(|e| e.to_string())
}

fn read_memory(
    storage: &Storage,
    id: i64,
    principal: Option<&TransportPrincipal>,
    track_access: bool,
) -> Result<Value, String> {
    storage
        .with_connection(|conn| {
            ensure_memory_access(conn, principal, id)?;
            let memory = if track_access {
                get_memory(conn, id)?
            } else {
                get_memory_readonly(conn, id)?
            };
            Ok(json!(memory))
        })
        .map_err(|e| e.to_string())
}

fn read_workspace(storage: &Storage, name: &str) -> Result<Value, String> {
    storage
        .with_connection(|conn| {
            let stats = get_workspace_stats(conn, name)?;
            Ok(json!(stats))
        })
        .map_err(|e| e.to_string())
}

fn read_workspace_memories(
    storage: &Storage,
    name: &str,
    query: Option<&str>,
) -> Result<Value, String> {
    let (limit, offset) = parse_pagination(query);

    storage
        .with_connection(|conn| {
            let opts = ListOptions {
                workspace: Some(name.to_string()),
                limit: Some(limit.unwrap_or(50)),
                offset,
                ..Default::default()
            };
            let memories = list_memories(conn, &opts)?;
            Ok(json!({
                "workspace": name,
                "count": memories.len(),
                "limit": limit.unwrap_or(50),
                "offset": offset.unwrap_or(0),
                "memories": memories,
            }))
        })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod resource_auth_tests {
    use super::*;
    use crate::auth::{PermissionSet, TokenClaims, UserId};
    use chrono::Utc;

    #[test]
    fn unscoped_token_without_memory_read_permission_is_denied() {
        let storage = Storage::open_in_memory().expect("in-memory storage");
        let no_read_principal = TransportPrincipal::from_token_claims(TokenClaims {
            user_id: UserId::from_string("no-read"),
            key_id: "key-no-read".to_string(),
            permissions: PermissionSet::new(),
            namespace: None,
            issued_at: Utc::now(),
            expires_at: None,
        })
        .expect("principal");

        assert!(
            read_resource_as(&storage, "engram://stats", Some(&no_read_principal)).is_err(),
            "unscoped token without Memory::Read must be denied read_resource_as"
        );
        assert!(
            authorize_resource_uri(&storage, "engram://stats", Some(&no_read_principal)).is_err(),
            "unscoped token without Memory::Read must be denied authorize_resource_uri"
        );
    }
}
