//! Capability-based authorization system
//!
//! This module implements capability tokens for list access control.
//! Key principles:
//! - No user accounts, logins, passwords, or sessions
//! - Possession of a token grants access (capability-based security)
//! - Tokens are high-entropy random values (128 bits minimum)
//! - Tokens are stored as SHA-256 hashes, never in plaintext
//! - Revocation is immediate and doesn't delete local data
//! - Authorization never blocks local operations (local-first)

use anyhow::{Context, Result};
use axum::{
    extract::{FromRequestParts, Query},
    http::{StatusCode, header::AUTHORIZATION, request::Parts},
    response::{IntoResponse, Response},
};
use rand::RngExt;
use serde::Deserialize;
use shared::Permission;
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::state::AppState;

/// Query parameter struct for token extraction (used by both the extractor
/// and the token management endpoints that accept `?token=...`).
#[derive(Deserialize, Default)]
pub struct TokenQuery {
    #[serde(default)]
    pub token: Option<String>,
}

/// Pull the raw token out of a request: `Authorization: Bearer …` first, then
/// the `?token=` query parameter. Callers should prefer the header — query
/// strings end up in logs and browser history.
pub fn raw_token(headers: &axum::http::HeaderMap, query: &TokenQuery) -> Result<String, AuthError> {
    if let Some(auth_header) = headers.get(AUTHORIZATION) {
        let header_val = auth_header.to_str().map_err(|_| AuthError::InvalidToken)?;
        return header_val
            .strip_prefix("Bearer ")
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .ok_or(AuthError::InvalidToken);
    }
    query
        .token
        .clone()
        .filter(|t| !t.is_empty())
        .ok_or(AuthError::InvalidToken)
}

/// Axum extractor that reads a capability token from either:
///   - `Authorization: Bearer TOKEN` header, or
///   - `?token=TOKEN` query parameter (fallback)
///
/// On success, yields the verified [`TokenInfo`]. On failure, returns a
/// [`AuthError::InvalidToken`] rejection (HTTP 403).
pub struct ExtractToken(pub TokenInfo);

impl FromRequestParts<AppState> for ExtractToken {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        if !state.auth_required {
            return Ok(ExtractToken(TokenInfo {
                list_id: uuid::Uuid::nil(),
                permission: shared::Permission::Write,
                created_at: 0,
                expires_at: None,
            }));
        }

        // Prefer Authorization: Bearer {token}; fall back to ?token=TOKEN.
        let query = Query::<TokenQuery>::from_request_parts(parts, state)
            .await
            .map(|Query(q)| q)
            .unwrap_or_default();
        let token_str = raw_token(&parts.headers, &query)?;

        let token_info = verify_token_string(&token_str, state.db.pool()).await?;
        Ok(ExtractToken(token_info))
    }
}

/// Length of raw token in bytes (128 bits = 16 bytes)
const TOKEN_LENGTH: usize = 16;

/// A capability token grants access to a specific list
#[derive(Debug, Clone)]
pub struct CapabilityToken {
    /// The raw token value (never stored in database)
    /// This is what gets sent in URLs and headers
    pub token: String,
    /// SHA-256 hash of the token (stored in database)
    pub token_hash: String,
}

impl CapabilityToken {
    /// Generate a new random capability token
    /// Uses cryptographically secure random number generator
    pub fn generate() -> Self {
        let mut bytes = [0u8; TOKEN_LENGTH];
        rand::rng().fill(&mut bytes);

        // Encode as base64url for URL safety (no padding)
        let token = base64_url::encode(&bytes);

        // Hash with SHA-256 for storage
        let token_hash = hash_token(&token);

        Self { token, token_hash }
    }

    /// Create from existing token string (for verification)
    pub fn from_token(token: String) -> Self {
        let token_hash = hash_token(&token);
        Self { token, token_hash }
    }
}

/// Hash a token using SHA-256
/// This is what gets stored in the database
fn hash_token(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let result = hasher.finalize();
    hex::encode(result)
}

/// Information about a verified capability token
#[derive(Debug, Clone)]
pub struct TokenInfo {
    pub list_id: Uuid,
    pub permission: Permission,
    pub created_at: i64,
    pub expires_at: Option<i64>,
}

/// Verify a capability token and return its associated permissions
/// This is a constant-time operation to prevent timing attacks
///
/// Returns:
/// - Ok(Some(TokenInfo)) if token is valid and not revoked/expired
/// - Ok(None) if token is invalid or revoked/expired
/// - Err if database error occurs
pub async fn verify_token(pool: &SqlitePool, token: &str) -> Result<Option<TokenInfo>> {
    let token_hash = hash_token(token);
    let now = chrono::Utc::now().timestamp_millis();

    // Query the database for the token
    let row = sqlx::query(
        r#"
        SELECT list_id, permission, created_at, expires_at, revoked_at
        FROM share_tokens
        WHERE token_hash = ?
        "#,
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await
    .context("Failed to verify token")?;

    let Some(row) = row else {
        return Ok(None);
    };

    // Check if token is revoked
    let revoked_at: Option<i64> = row.try_get("revoked_at")?;
    if revoked_at.is_some() {
        return Ok(None);
    }

    // Check if token is expired
    let expires_at: Option<i64> = row.try_get("expires_at")?;
    if let Some(exp) = expires_at
        && now > exp
    {
        return Ok(None);
    }

    // Parse list_id
    let list_id_str: String = row.try_get("list_id")?;
    let list_id = Uuid::parse_str(&list_id_str).context("Invalid list_id in token")?;

    // Parse permission
    let permission_str: String = row.try_get("permission")?;
    let permission = permission_str
        .parse::<Permission>()
        .map_err(|_| anyhow::anyhow!("Invalid permission: {}", permission_str))?;

    let created_at: i64 = row.try_get("created_at")?;

    Ok(Some(TokenInfo {
        list_id,
        permission,
        created_at,
        expires_at,
    }))
}

/// Create a new capability token for a list
pub async fn create_token(
    pool: &SqlitePool,
    list_id: Uuid,
    permission: Permission,
    expires_at: Option<i64>,
    device_id: Option<String>,
) -> Result<CapabilityToken> {
    let token = CapabilityToken::generate();
    let now = chrono::Utc::now().timestamp_millis();

    sqlx::query(
        r#"
        INSERT INTO share_tokens (token_hash, list_id, permission, created_at, expires_at, created_by_device_id)
        VALUES (?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(&token.token_hash)
    .bind(list_id.to_string())
    .bind(permission.as_str())
    .bind(now)
    .bind(expires_at)
    .bind(device_id)
    .execute(pool)
    .await
    .context("Failed to create token")?;

    Ok(token)
}

/// Mint the first token for a list, atomically: the insert only happens if
/// the list has no tokens yet, in a single SQL statement, so two concurrent
/// bootstrap requests cannot both succeed. Returns `None` if tokens already
/// existed.
pub async fn create_bootstrap_token_if_none(
    pool: &SqlitePool,
    list_id: Uuid,
    permission: Permission,
    expires_at: Option<i64>,
    device_id: Option<String>,
) -> Result<Option<CapabilityToken>> {
    let token = CapabilityToken::generate();
    let now = chrono::Utc::now().timestamp_millis();

    let result = sqlx::query(
        r#"
        INSERT INTO share_tokens (token_hash, list_id, permission, created_at, expires_at, created_by_device_id)
        SELECT ?, ?, ?, ?, ?, ?
        WHERE NOT EXISTS (SELECT 1 FROM share_tokens WHERE list_id = ?)
        "#,
    )
    .bind(&token.token_hash)
    .bind(list_id.to_string())
    .bind(permission.as_str())
    .bind(now)
    .bind(expires_at)
    .bind(device_id)
    .bind(list_id.to_string())
    .execute(pool)
    .await
    .context("Failed to create bootstrap token")?;

    Ok((result.rows_affected() > 0).then_some(token))
}

/// Revoke a capability token by its hash
/// Returns true if token was revoked, false if it didn't exist
pub async fn revoke_token(pool: &SqlitePool, token: &str) -> Result<bool> {
    let token_hash = hash_token(token);
    let now = chrono::Utc::now().timestamp_millis();

    let result = sqlx::query(
        r#"
        UPDATE share_tokens
        SET revoked_at = ?
        WHERE token_hash = ? AND revoked_at IS NULL
        "#,
    )
    .bind(now)
    .bind(&token_hash)
    .execute(pool)
    .await
    .context("Failed to revoke token")?;

    Ok(result.rows_affected() > 0)
}

/// List all active tokens for a list (for management UI)
pub async fn list_tokens_for_list(pool: &SqlitePool, list_id: Uuid) -> Result<Vec<TokenRecord>> {
    let records = sqlx::query_as::<_, TokenRecord>(
        r#"
        SELECT id, token_hash, list_id, permission, created_at, expires_at, revoked_at, created_by_device_id
        FROM share_tokens
        WHERE list_id = ?
        ORDER BY created_at DESC
        "#,
    )
    .bind(list_id.to_string())
    .fetch_all(pool)
    .await
    .context("Failed to list tokens")?;

    Ok(records)
}

/// Database record for a share token
#[derive(Debug, Clone)]
pub struct TokenRecord {
    pub id: i64,
    pub token_hash: String,
    pub list_id: Uuid,
    pub permission: Permission,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub created_by_device_id: Option<String>,
}

impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for TokenRecord {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;

        let list_id_str: String = row.try_get("list_id")?;
        let list_id = Uuid::parse_str(&list_id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let permission_str: String = row.try_get("permission")?;
        let permission = permission_str
            .parse::<Permission>()
            .map_err(|_| sqlx::Error::Decode(format!("Invalid permission: {}", permission_str).into()))?;

        Ok(TokenRecord {
            id: row.try_get("id")?,
            token_hash: row.try_get("token_hash")?,
            list_id,
            permission,
            created_at: row.try_get("created_at")?,
            expires_at: row.try_get("expires_at")?,
            revoked_at: row.try_get("revoked_at")?,
            created_by_device_id: row.try_get("created_by_device_id")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_token_generation() {
        let token1 = CapabilityToken::generate();
        let token2 = CapabilityToken::generate();

        // Tokens should be different
        assert_ne!(token1.token, token2.token);
        assert_ne!(token1.token_hash, token2.token_hash);

        // Token should be base64url encoded
        assert!(!token1.token.contains('='), "Token should not have padding");
        assert!(!token1.token.contains('+'), "Token should be URL-safe");
        assert!(!token1.token.contains('/'), "Token should be URL-safe");

        // Hash should be hex-encoded SHA-256 (64 characters)
        assert_eq!(token1.token_hash.len(), 64);
        assert!(token1.token_hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn test_token_from_existing() {
        let original = CapabilityToken::generate();
        let recreated = CapabilityToken::from_token(original.token.clone());

        // Same token should produce same hash
        assert_eq!(original.token_hash, recreated.token_hash);
    }

    #[test]
    fn test_hash_deterministic() {
        let token = "test-token-123";
        let hash1 = hash_token(token);
        let hash2 = hash_token(token);

        // Same input should produce same hash
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_permission_helpers() {
        assert!(Permission::Write.can_write());
        assert!(!Permission::Read.can_write());

        assert!(Permission::Write.can_read());
        assert!(Permission::Read.can_read());
    }

    #[test]
    fn test_permission_string_conversion() {
        assert_eq!(Permission::Read.as_str(), "read");
        assert_eq!(Permission::Write.as_str(), "write");

        assert_eq!("read".parse::<Permission>(), Ok(Permission::Read));
        assert_eq!("write".parse::<Permission>(), Ok(Permission::Write));
        assert!("invalid".parse::<Permission>().is_err());

        // Case insensitive
        assert_eq!("READ".parse::<Permission>(), Ok(Permission::Read));
        assert_eq!("WRITE".parse::<Permission>(), Ok(Permission::Write));
    }
}

/// Helper to verify a token string
/// Returns the token info if valid
pub async fn verify_token_string(token: &str, pool: &SqlitePool) -> Result<TokenInfo, AuthError> {
    verify_token(pool, token)
        .await
        .map_err(|_| AuthError::InternalError)?
        .ok_or(AuthError::InvalidToken)
}

/// Authorization errors
#[derive(Debug)]
pub enum AuthError {
    InvalidToken,
    InsufficientPermission,
    InternalError,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AuthError::InvalidToken => (StatusCode::FORBIDDEN, "Invalid, expired, or revoked capability token"),
            AuthError::InsufficientPermission => (StatusCode::FORBIDDEN, "Insufficient permissions for this operation"),
            AuthError::InternalError => (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"),
        };

        (status, message).into_response()
    }
}

/// Helper to check write permission
pub fn require_write(token_info: &TokenInfo) -> Result<(), AuthError> {
    if token_info.permission.can_write() {
        Ok(())
    } else {
        Err(AuthError::InsufficientPermission)
    }
}
