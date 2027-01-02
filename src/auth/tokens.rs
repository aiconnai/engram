//! API key and token management

use crate::auth::{PermissionSet, UserId};
use crate::error::{EngramError, Result};
use chrono::{DateTime, Utc};
use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// API key with prefix for easy identification
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    pub id: String,
    pub user_id: UserId,
    pub name: String,
    pub key_prefix: String,
    pub permissions: PermissionSet,
    pub namespace: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
}

/// Token claims for validation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenClaims {
    pub user_id: UserId,
    pub key_id: String,
    pub permissions: PermissionSet,
    pub namespace: Option<String>,
    pub issued_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
}

impl TokenClaims {
    /// Check if the token is expired
    pub fn is_expired(&self) -> bool {
        if let Some(exp) = self.expires_at {
            return Utc::now() > exp;
        }
        false
    }
}

/// API key manager
pub struct ApiKeyManager<'a> {
    conn: &'a Connection,
}

impl<'a> ApiKeyManager<'a> {
    /// Create a new API key manager
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Generate a new API key
    /// Returns (ApiKey, raw_key) - raw_key should only be shown once
    pub fn create_api_key(
        &self,
        user_id: &UserId,
        name: &str,
        permissions: PermissionSet,
        namespace: Option<String>,
        expires_in_days: Option<i64>,
    ) -> Result<(ApiKey, String)> {
        let id = Uuid::new_v4().to_string();
        let raw_key = generate_api_key();
        let (key_salt, key_hash) = hash_key(&raw_key);
        let key_prefix = &raw_key[..12]; // Show first 12 chars for identification

        let expires_at = expires_in_days
            .map(|days| {
                let delta = chrono::Duration::try_days(days).ok_or_else(|| {
                    EngramError::InvalidInput("expires_in_days out of range".into())
                })?;
                Utc::now()
                    .checked_add_signed(delta)
                    .ok_or_else(|| EngramError::InvalidInput("expires_in_days out of range".into()))
            })
            .transpose()?;

        let permissions_json = serde_json::to_string(&permissions)?;
        let now = Utc::now();
        let created_at_str = now.to_rfc3339();

        self.conn.execute(
            r#"
            INSERT INTO api_keys (id, user_id, key_hash, key_salt, key_prefix, name, permissions, namespace, expires_at, is_active, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10)
            "#,
            params![
                id,
                user_id.as_str(),
                key_hash,
                key_salt,
                key_prefix,
                name,
                permissions_json,
                namespace,
                expires_at.map(|dt| dt.to_rfc3339()),
                created_at_str,
            ],
        )?;

        let api_key = ApiKey {
            id,
            user_id: user_id.clone(),
            name: name.to_string(),
            key_prefix: key_prefix.to_string(),
            permissions,
            namespace,
            expires_at,
            last_used_at: None,
            is_active: true,
            created_at: now,
        };

        Ok((api_key, raw_key))
    }

    /// Validate an API key and return claims
    pub fn validate_key(&self, raw_key: &str) -> Result<Option<TokenClaims>> {
        // Use the key prefix to narrow the DB search, then verify the hash in-process.
        // `get` is `None` both for keys shorter than 12 bytes and for keys whose
        // byte 12 is not a char boundary (such keys can never be ours).
        let Some(key_prefix) = raw_key.get(..12) else {
            return Ok(None);
        };

        let mut stmt = self.conn.prepare(
            r#"
            SELECT ak.id, ak.user_id, ak.permissions, ak.namespace, ak.expires_at,
                   u.is_active as user_active, ak.key_hash, ak.key_salt
            FROM api_keys ak
            JOIN users u ON ak.user_id = u.id
            WHERE ak.key_prefix = ?1 AND ak.is_active = 1
            "#,
        )?;

        type Row = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            bool,
            String,
            String,
        );
        let rows: Vec<Row> = stmt
            .query_map(params![key_prefix], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let result = rows
            .into_iter()
            .find(|(_, _, _, _, _, _, stored_hash, salt)| {
                // Constant-time comparison to avoid leaking the stored hash via
                // timing of byte-wise string equality.
                hash_key_with_salt(raw_key, salt)
                    .as_bytes()
                    .ct_eq(stored_hash.as_bytes())
                    .into()
            });

        if let Some((
            key_id,
            user_id,
            permissions_json,
            namespace,
            expires_at_str,
            user_active,
            _,
            _,
        )) = result
        {
            if !user_active {
                return Ok(None);
            }

            let expires_at = match expires_at_str {
                Some(s) => match DateTime::parse_from_rfc3339(&s) {
                    Ok(dt) => Some(dt.with_timezone(&Utc)),
                    // Fail closed on unreadable/corrupt expiration timestamps.
                    Err(_) => return Ok(None),
                },
                None => None,
            };

            // Check expiration
            if let Some(exp) = expires_at {
                if Utc::now() > exp {
                    return Ok(None);
                }
            }

            // Update last used with RFC3339 UTC timestamp (Invariant #3).
            let last_used_now = Utc::now().to_rfc3339();
            self.conn.execute(
                "UPDATE api_keys SET last_used_at = ?1 WHERE id = ?2",
                params![last_used_now, key_id],
            )?;

            let permissions: PermissionSet = serde_json::from_str(&permissions_json)?;

            Ok(Some(TokenClaims {
                user_id: UserId::from_string(user_id),
                key_id,
                permissions,
                namespace,
                issued_at: Utc::now(),
                expires_at,
            }))
        } else {
            Ok(None)
        }
    }

    /// Get API key by ID (without the raw key)
    pub fn get_key(&self, id: &str) -> Result<Option<ApiKey>> {
        self.conn
            .query_row(
                r#"
                SELECT id, user_id, key_prefix, name, permissions, namespace, expires_at, last_used_at, is_active, created_at
                FROM api_keys WHERE id = ?1
                "#,
                params![id],
                |row| {
                    let permissions_json: String = row.get(4)?;
                    Ok(ApiKey {
                        id: row.get(0)?,
                        user_id: UserId::from_string(row.get::<_, String>(1)?),
                        key_prefix: row.get(2)?,
                        name: row.get(3)?,
                        permissions: serde_json::from_str(&permissions_json).unwrap_or_default(),
                        namespace: row.get(5)?,
                        expires_at: row.get::<_, Option<String>>(6)?
                            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                            .map(|dt| dt.with_timezone(&Utc)),
                        last_used_at: row.get::<_, Option<String>>(7)?
                            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                            .map(|dt| dt.with_timezone(&Utc)),
                        is_active: row.get(8)?,
                        created_at: DateTime::parse_from_rfc3339(&row.get::<_, String>(9)?)
                            .map(|dt| dt.with_timezone(&Utc))
                            .unwrap_or_else(|_| Utc::now()),
                    })
                },
            )
            .optional()
            .map_err(EngramError::from)
    }

    /// List API keys for a user
    pub fn list_keys(&self, user_id: &UserId) -> Result<Vec<ApiKey>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, user_id, key_prefix, name, permissions, namespace, expires_at, last_used_at, is_active, created_at
            FROM api_keys WHERE user_id = ?1 ORDER BY created_at DESC
            "#,
        )?;

        let keys = stmt
            .query_map(params![user_id.as_str()], |row| {
                let permissions_json: String = row.get(4)?;
                Ok(ApiKey {
                    id: row.get(0)?,
                    user_id: UserId::from_string(row.get::<_, String>(1)?),
                    key_prefix: row.get(2)?,
                    name: row.get(3)?,
                    permissions: serde_json::from_str(&permissions_json).unwrap_or_default(),
                    namespace: row.get(5)?,
                    expires_at: row
                        .get::<_, Option<String>>(6)?
                        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                        .map(|dt| dt.with_timezone(&Utc)),
                    last_used_at: row
                        .get::<_, Option<String>>(7)?
                        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                        .map(|dt| dt.with_timezone(&Utc)),
                    is_active: row.get(8)?,
                    created_at: DateTime::parse_from_rfc3339(&row.get::<_, String>(9)?)
                        .map(|dt| dt.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(keys)
    }

    /// Revoke an API key
    pub fn revoke_key(&self, id: &str) -> Result<bool> {
        let updated = self.conn.execute(
            "UPDATE api_keys SET is_active = 0 WHERE id = ?1",
            params![id],
        )?;
        Ok(updated > 0)
    }

    /// Delete an API key
    pub fn delete_key(&self, id: &str) -> Result<bool> {
        let deleted = self
            .conn
            .execute("DELETE FROM api_keys WHERE id = ?1", params![id])?;
        Ok(deleted > 0)
    }
}

/// Generate a secure API key
fn generate_api_key() -> String {
    let mut rng = rand::thread_rng();
    let bytes: Vec<u8> = (0..32).map(|_| rng.gen()).collect();
    format!("eng_{}", hex::encode(bytes))
}

/// Generate a random 16-byte salt and return `(salt_hex, hash_hex)`.
///
/// The salt is unique per call, so two invocations with the same key produce
/// different hashes. This defends against rainbow-table attacks: an attacker
/// who obtains the hash database cannot precompute a lookup table without
/// knowing each row's individual salt.
///
/// The hash is computed as SHA-256(salt_bytes || key_bytes).
fn hash_key(key: &str) -> (String, String) {
    let mut rng = rand::thread_rng();
    let salt_bytes: Vec<u8> = (0..16).map(|_| rng.gen()).collect();
    let salt_hex = hex::encode(&salt_bytes);
    let hash = hash_key_with_salt(key, &salt_hex);
    (salt_hex, hash)
}

/// Recompute the hash for a key given an existing salt (hex-encoded).
fn hash_key_with_salt(key: &str, salt_hex: &str) -> String {
    let salt_bytes = hex::decode(salt_hex).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(&salt_bytes);
    hasher.update(key.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{init_auth_tables, Permission, ResourceType, User, UserManager};

    fn setup_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init_auth_tables(&conn).unwrap();
        conn
    }

    #[test]
    fn test_validate_key_rejects_short_and_non_ascii_keys_without_panic() {
        let conn = setup_db();
        let manager = ApiKeyManager::new(&conn);

        // Byte 12 falls inside a multibyte char; length is >= 12 bytes.
        let split = format!("eng_abcdefg{}tail", "é");
        assert!(split.len() >= 12 && !split.is_char_boundary(12));
        for key in [
            "",
            "eng_",
            "short",
            split.as_str(),
            "\u{202e}\u{200d}ééééééééé",
            "e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}",
        ] {
            assert!(manager.validate_key(key).unwrap().is_none(), "key {key:?}");
        }
    }

    #[test]
    fn test_create_and_validate_api_key() {
        let conn = setup_db();

        // Create user first
        let user = User::new("testuser");
        UserManager::new(&conn).create_user(&user, None).unwrap();

        // Create API key
        let manager = ApiKeyManager::new(&conn);
        let (api_key, raw_key) = manager
            .create_api_key(
                &user.id,
                "Test Key",
                PermissionSet::standard_user(),
                None,
                None,
            )
            .unwrap();

        assert!(raw_key.starts_with("eng_"));
        assert_eq!(api_key.name, "Test Key");

        // Validate key
        let claims = manager.validate_key(&raw_key).unwrap().unwrap();
        assert_eq!(claims.user_id, user.id);
        assert!(claims
            .permissions
            .has_permission(Permission::Read, ResourceType::Memory));
    }

    #[test]
    fn test_validate_invalid_key() {
        let conn = setup_db();
        let manager = ApiKeyManager::new(&conn);

        let claims = manager.validate_key("eng_invalid_key_here").unwrap();
        assert!(claims.is_none());
    }

    #[test]
    fn test_revoke_key() {
        let conn = setup_db();

        let user = User::new("testuser");
        UserManager::new(&conn).create_user(&user, None).unwrap();

        let manager = ApiKeyManager::new(&conn);
        let (api_key, raw_key) = manager
            .create_api_key(
                &user.id,
                "Revoke Test",
                PermissionSet::read_only(),
                None,
                None,
            )
            .unwrap();

        // Key should work
        assert!(manager.validate_key(&raw_key).unwrap().is_some());

        // Revoke key
        manager.revoke_key(&api_key.id).unwrap();

        // Key should no longer work
        assert!(manager.validate_key(&raw_key).unwrap().is_none());
    }

    #[test]
    fn test_expired_key() {
        let conn = setup_db();

        let user = User::new("testuser");
        UserManager::new(&conn).create_user(&user, None).unwrap();

        let manager = ApiKeyManager::new(&conn);

        // Create key that expires in -1 days (already expired)
        // We'll manually set the expiration to test
        let (_api_key, raw_key) = manager
            .create_api_key(
                &user.id,
                "Expiring Key",
                PermissionSet::read_only(),
                None,
                Some(-1),
            )
            .unwrap();

        // Key should be expired
        let claims = manager.validate_key(&raw_key).unwrap();
        assert!(claims.is_none());
    }

    #[test]
    fn test_list_keys() {
        let conn = setup_db();

        let user = User::new("testuser");
        UserManager::new(&conn).create_user(&user, None).unwrap();

        let manager = ApiKeyManager::new(&conn);
        manager
            .create_api_key(&user.id, "Key 1", PermissionSet::read_only(), None, None)
            .unwrap();
        manager
            .create_api_key(
                &user.id,
                "Key 2",
                PermissionSet::standard_user(),
                None,
                None,
            )
            .unwrap();

        let keys = manager.list_keys(&user.id).unwrap();
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn test_hash_key_includes_salt_and_is_unique() {
        let (salt1, hash1) = hash_key("eng_samekey");
        let (salt2, hash2) = hash_key("eng_samekey");
        assert_ne!(salt1, salt2, "salts must be unique per call");
        assert_ne!(hash1, hash2, "hashes must differ when salts differ");
    }

    #[test]
    fn test_hash_key_verify_roundtrip() {
        let raw = "eng_testkey123";
        let (salt, hash) = hash_key(raw);
        let recomputed = hash_key_with_salt(raw, &salt);
        assert_eq!(hash, recomputed, "recompute with same salt must match");
    }

    #[test]
    fn test_hash_key_wrong_key_differs() {
        let (salt, hash) = hash_key("eng_rightkey");
        let wrong = hash_key_with_salt("eng_wrongkey", &salt);
        assert_ne!(hash, wrong, "different key with same salt must not match");
    }

    #[test]
    fn test_create_api_key_stores_salt() {
        let conn = setup_db();
        let user = User::new("saltuser");
        UserManager::new(&conn).create_user(&user, None).unwrap();

        let manager = ApiKeyManager::new(&conn);
        manager
            .create_api_key(
                &user.id,
                "Salt Test",
                PermissionSet::standard_user(),
                None,
                None,
            )
            .unwrap();

        let salt: String = conn
            .query_row("SELECT key_salt FROM api_keys LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert!(!salt.is_empty(), "key_salt must be stored");
    }

    #[test]
    fn test_api_key_timestamps_are_rfc3339_and_corrupt_expires_at_fails_closed() {
        let conn = setup_db();
        let user = User::new("rfcuser");
        UserManager::new(&conn).create_user(&user, None).unwrap();

        let manager = ApiKeyManager::new(&conn);
        let (key, raw_key) = manager
            .create_api_key(
                &user.id,
                "RFC3339 Key",
                PermissionSet::standard_user(),
                None,
                None,
            )
            .unwrap();

        let created_raw: String = conn
            .query_row(
                "SELECT created_at FROM api_keys WHERE id = ?1",
                params![key.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            DateTime::parse_from_rfc3339(&created_raw).is_ok(),
            "created_at must be RFC3339 (Invariant #3), got: {created_raw}"
        );

        let claims = manager.validate_key(&raw_key).unwrap();
        assert!(claims.is_some(), "valid key must authenticate");

        let last_used_raw: String = conn
            .query_row(
                "SELECT last_used_at FROM api_keys WHERE id = ?1",
                params![key.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            DateTime::parse_from_rfc3339(&last_used_raw).is_ok(),
            "last_used_at must be RFC3339 (Invariant #3), got: {last_used_raw}"
        );
        let fetched = manager.get_key(&key.id).unwrap().unwrap();
        assert!(
            fetched.last_used_at.is_some(),
            "get_key must parse RFC3339 last_used_at"
        );

        // Corrupt expires_at must fail closed (reject key), never silently skip expiry.
        conn.execute(
            "UPDATE api_keys SET expires_at = 'not-a-timestamp' WHERE id = ?1",
            params![key.id],
        )
        .unwrap();
        let corrupt_result = manager.validate_key(&raw_key).unwrap();
        assert!(
            corrupt_result.is_none(),
            "unparseable expires_at must fail closed and reject the key"
        );
    }
}
