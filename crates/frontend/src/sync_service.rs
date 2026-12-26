use crate::app_config::FrontendConfig;
use crate::log_debug;
use serde::Deserialize;
use shared::{CreateListRequest, List, Mutation, SyncRequest, SyncResponse};
use uuid::Uuid;
use web_sys::console;

/// Categorized sync errors for proper handling and retry logic
#[derive(Debug, Clone)]
pub enum SyncError {
    /// Network-level errors (no connection, timeout, DNS failure)
    /// These are temporary and should be retried with backoff
    Network(String),

    /// HTTP 4xx errors indicating client mistakes
    /// These are often permanent and need different handling
    ClientError {
        status: u16,
        message: String,
        /// Whether this error is retriable (e.g., 429 rate limit vs 400 bad request)
        retriable: bool,
    },

    /// HTTP 5xx errors indicating server problems
    /// These are temporary and should be retried
    ServerError { status: u16, message: String },

    /// JSON serialization/deserialization errors
    /// Usually indicates version mismatch or corruption
    SerializationError(String),

    /// Foreign key constraint violations
    /// Special case of ClientError that needs auto-fix logic
    ForeignKeyViolation {
        message: String,
        missing_list_id: Option<Uuid>,
    },

    /// The token was revoked or has expired, so it will never work again.
    TokenAuthenticationFailed { message: String },

    /// The token may still be good: the server may be running with the wrong database, or
    /// something in front of it may have answered.
    TokenNotRecognised { message: String },

    /// The token is valid but only grants read access, so the changes sent with it were refused.
    ReadOnly,

    /// The list was deleted on the server; the local copy should be discarded.
    ListDeleted,

    /// The server itself has no such thing, which a 404 from something in front of it does not say.
    NotFound,

    /// The server speaks an older protocol than this client; retry once it has been updated.
    ServerOutdated,
}

impl SyncError {
    /// Returns true if this error should be retried
    pub fn is_retriable(&self) -> bool {
        match self {
            SyncError::Network(_) => true,
            SyncError::ClientError { retriable, .. } => *retriable,
            SyncError::ServerError { .. } => true,
            SyncError::SerializationError(_) => false,
            // Foreign key violations are NOT retriable until we implement auto-fix (Step 6)
            // They need manual intervention or the auto-fix logic to inject missing list mutations
            SyncError::ForeignKeyViolation { .. } => false,
            // Token auth failures are NOT retriable - user needs new token
            SyncError::TokenAuthenticationFailed { .. } => false,
            SyncError::TokenNotRecognised { .. } => true,
            SyncError::ReadOnly => false,
            SyncError::ListDeleted | SyncError::NotFound => false,
            SyncError::ServerOutdated => true,
        }
    }

    /// Returns a user-friendly error message
    pub fn user_message(&self) -> String {
        match self {
            SyncError::Network(msg) => format!("Network error: {}", msg),
            SyncError::ClientError { message, .. } => format!("Sync error: {}", message),
            SyncError::ServerError { status, .. } => {
                format!("Server error ({}). Please try again later.", status)
            }
            SyncError::SerializationError(msg) => {
                format!("Data format error: {}. App may need updating.", msg)
            }
            SyncError::ForeignKeyViolation { message, .. } => {
                format!("Sync conflict: {}", message)
            }
            SyncError::TokenAuthenticationFailed { message } => {
                format!(
                    "Access to this list was removed ({}). Your copy stays on this device but no longer syncs; ask for a new share link.",
                    message
                )
            }
            SyncError::TokenNotRecognised { message } => {
                format!("The server did not accept this device's access: {message}")
            }
            SyncError::ReadOnly => {
                "This list is shared with you as read only, so your changes to it were not saved.".to_string()
            }
            SyncError::ListDeleted => "This list was deleted on another device.".to_string(),
            SyncError::NotFound => "The server could not find this.".to_string(),
            SyncError::ServerOutdated => "The server is being updated; changes will sync shortly.".to_string(),
        }
    }

    /// Parse HTTP status and body into appropriate error type
    fn from_http_error(status: u16, body: String) -> Self {
        let (errcode, message) = parse_error_body(&body);
        if errcode.as_deref() == Some("LIST_DELETED") {
            return SyncError::ListDeleted;
        }
        if errcode.as_deref() == Some("NOT_FOUND") {
            return SyncError::NotFound;
        }
        if errcode.as_deref() == Some("PROTOCOL_UNSUPPORTED") {
            return SyncError::ServerOutdated;
        }
        if errcode.as_deref() == Some("INSUFFICIENT_PERMISSION") {
            return SyncError::ReadOnly;
        }
        if status == 403 {
            match errcode.as_deref() {
                Some("TOKEN_REVOKED" | "TOKEN_EXPIRED") => return SyncError::TokenAuthenticationFailed { message },
                Some("TOKEN_UNKNOWN") | None => return SyncError::TokenNotRecognised { message },
                Some(_) => {}
            }
        }
        let body = message;

        // Check for foreign key violation (list doesn't exist)
        if status == 400 && body.contains("list") && body.contains("does not exist") {
            // Try to extract list ID from error message
            let missing_list_id = body
                .split("list ")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .and_then(|id_str| Uuid::parse_str(id_str).ok());

            return SyncError::ForeignKeyViolation {
                message: body,
                missing_list_id,
            };
        }

        match status {
            400..=499 => {
                // Most 4xx errors are not retriable
                let retriable = matches!(status, 408 | 429); // Request Timeout, Too Many Requests
                SyncError::ClientError {
                    status,
                    message: body,
                    retriable,
                }
            }
            500..=599 => SyncError::ServerError { status, message: body },
            _ => SyncError::ClientError {
                status,
                message: body,
                retriable: false,
            },
        }
    }

    fn network(context: &str, e: impl std::fmt::Debug) -> Self {
        let config = FrontendConfig::get();
        let error = format!(
            "{context}: {e:?}. Make sure the backend is running at: {}",
            config.api_url
        );
        console::error_1(&error.clone().into());
        SyncError::Network(error)
    }
}

/// Splits a `{"errcode": ..., "error": ...}` body into its parts; a non-JSON body is the message.
fn parse_error_body(body: &str) -> (Option<String>, String) {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(value) if value.is_object() => (
            value["errcode"].as_str().map(str::to_string),
            value["error"].as_str().unwrap_or(body).to_string(),
        ),
        _ => (None, body.to_string()),
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.user_message())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub token: String,
    pub permission: String,
}

/// One token of a list as reported by `GET /api/lists/{id}/tokens`; never the token itself.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TokenSummary {
    pub id: i64,
    pub permission: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub created_by_device_id: Option<String>,
    pub is_current: bool,
}

/// What `GET /api/tokens/info` reports about the token presented to it.
#[derive(Debug, Clone, Deserialize)]
pub struct TokenInfo {
    pub list_id: Uuid,
    pub list_name: String,
    pub permission: String,
    pub expires_at: Option<i64>,
}

#[derive(Clone, Copy, Default)]
pub struct SyncService;

impl SyncService {
    pub fn new() -> Self {
        Self
    }

    /// Returns the server's answer for one list: mutations after `since`, or a snapshot when
    /// `since` is `None` or older than the retained history.
    pub async fn sync_list(
        &self,
        token: &str,
        mutations: Vec<Mutation>,
        since: Option<i64>,
        device_id: &str,
    ) -> Result<SyncResponse, SyncError> {
        let url = FrontendConfig::get().api_endpoint("sync");
        let payload = SyncRequest {
            mutations,
            since,
            device_id: Some(device_id.to_string()),
            protocol: shared::PROTOCOL_VERSION,
        };
        let request = gloo_net::http::Request::post(&url)
            .header("Authorization", &format!("Bearer {token}"))
            .json(&payload)
            .map_err(|e| SyncError::SerializationError(format!("JSON serialize error: {:?}", e)))?;
        let response = ok_or_error(request.send().await, "Failed to sync").await?;
        response
            .json()
            .await
            .map_err(|e| SyncError::SerializationError(format!("JSON parse error: {:?}", e)))
    }

    /// Safe to repeat with the same token.
    pub async fn register_list(&self, list: &List, token: &str) -> Result<(), SyncError> {
        let url = FrontendConfig::get().api_endpoint("lists");
        let payload = CreateListRequest {
            list_id: list.id,
            name: list.name.clone(),
            position: list.position.clone(),
            is_default: list.is_default,
            token: token.to_string(),
            device_id: Some(crate::device_id::get_or_create_device_id()),
        };
        let request = gloo_net::http::Request::post(&url)
            .json(&payload)
            .map_err(|e| SyncError::SerializationError(format!("JSON serialize error: {:?}", e)))?;
        ok_or_error(request.send().await, "Failed to register list").await?;
        Ok(())
    }

    pub async fn mint_share_token(
        &self,
        list_id: Uuid,
        token: &str,
        permission: &str,
        expires_at: Option<i64>,
    ) -> Result<TokenResponse, SyncError> {
        let url = format!(
            "{}/api/lists/{}/tokens/authorized",
            FrontendConfig::get().api_url,
            list_id
        );
        let payload = serde_json::json!({
            "permission": permission,
            "expires_at": expires_at,
            "device_id": crate::device_id::get_or_create_device_id()
        });
        let request = gloo_net::http::Request::post(&url)
            .header("Authorization", &format!("Bearer {token}"))
            .json(&payload)
            .map_err(|e| SyncError::SerializationError(format!("JSON serialize error: {:?}", e)))?;
        let response = ok_or_error(request.send().await, "Failed to mint share token").await?;
        response
            .json()
            .await
            .map_err(|e| SyncError::SerializationError(format!("JSON parse error: {:?}", e)))
    }

    pub async fn token_info(&self, token: &str) -> Result<TokenInfo, SyncError> {
        let url = FrontendConfig::get().api_endpoint("tokens/info");
        let request = gloo_net::http::Request::get(&url).header("Authorization", &format!("Bearer {token}"));
        let response = ok_or_error(request.send().await, "Failed to look up token").await?;
        response
            .json()
            .await
            .map_err(|e| SyncError::SerializationError(format!("JSON parse error: {:?}", e)))
    }

    /// Returns every token minted for the list, oldest last.
    pub async fn list_tokens(&self, list_id: Uuid, token: &str) -> Result<Vec<TokenSummary>, SyncError> {
        let url = format!("{}/api/lists/{}/tokens", FrontendConfig::get().api_url, list_id);
        let response = ok_or_error(
            gloo_net::http::Request::get(&url)
                .header("Authorization", &format!("Bearer {token}"))
                .send()
                .await,
            "Failed to list tokens",
        )
        .await?;
        response
            .json()
            .await
            .map_err(|e| SyncError::SerializationError(format!("JSON parse error: {:?}", e)))
    }

    pub async fn revoke_token_by_id(&self, list_id: Uuid, token_id: i64, token: &str) -> Result<(), SyncError> {
        let url = format!(
            "{}/api/lists/{}/tokens/{}",
            FrontendConfig::get().api_url,
            list_id,
            token_id
        );
        ok_or_error(
            gloo_net::http::Request::delete(&url)
                .header("Authorization", &format!("Bearer {token}"))
                .send()
                .await,
            "Failed to revoke token",
        )
        .await?;
        Ok(())
    }
}

async fn ok_or_error(
    result: Result<gloo_net::http::Response, gloo_net::Error>,
    context: &str,
) -> Result<gloo_net::http::Response, SyncError> {
    let response = result.map_err(|e| SyncError::network(context, e))?;
    if response.ok() {
        return Ok(response);
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log_debug!("❌ HTTP {} error: {}", status, body);
    Err(SyncError::from_http_error(status, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::Item;

    // --- SyncError::is_retriable ---

    #[test]
    fn test_network_error_is_retriable() {
        let err = SyncError::Network("connection refused".to_string());
        assert!(err.is_retriable());
    }

    #[test]
    fn test_server_error_is_retriable() {
        let err = SyncError::ServerError {
            status: 503,
            message: "service unavailable".to_string(),
        };
        assert!(err.is_retriable());
    }

    #[test]
    fn test_serialization_error_not_retriable() {
        let err = SyncError::SerializationError("unexpected token".to_string());
        assert!(!err.is_retriable());
    }

    #[test]
    fn test_fk_violation_not_retriable() {
        let err = SyncError::ForeignKeyViolation {
            message: "list X does not exist".to_string(),
            missing_list_id: None,
        };
        assert!(!err.is_retriable());
    }

    #[test]
    fn test_token_auth_failed_not_retriable() {
        let err = SyncError::TokenAuthenticationFailed {
            message: "revoked".to_string(),
        };
        assert!(!err.is_retriable());
    }

    #[test]
    fn test_client_error_respects_retriable_flag() {
        let retriable = SyncError::ClientError {
            status: 429,
            message: "rate limited".to_string(),
            retriable: true,
        };
        let permanent = SyncError::ClientError {
            status: 400,
            message: "bad request".to_string(),
            retriable: false,
        };
        assert!(retriable.is_retriable());
        assert!(!permanent.is_retriable());
    }

    // --- SyncError::from_http_error ---

    #[test]
    fn test_from_http_error_tells_refusals_apart() {
        let body = |errcode: &str| format!(r#"{{"errcode":"{errcode}","error":"no"}}"#);
        let read_only = SyncError::from_http_error(403, body("INSUFFICIENT_PERMISSION"));
        assert!(matches!(read_only, SyncError::ReadOnly));
        assert!(!read_only.is_retriable());
        for errcode in ["TOKEN_REVOKED", "TOKEN_EXPIRED"] {
            let err = SyncError::from_http_error(403, body(errcode));
            assert!(matches!(err, SyncError::TokenAuthenticationFailed { .. }), "{errcode}");
        }
        for body in [body("TOKEN_UNKNOWN"), String::new(), "<h1>Forbidden</h1>".to_string()] {
            let err = SyncError::from_http_error(403, body.clone());
            assert!(matches!(err, SyncError::TokenNotRecognised { .. }), "{body}");
            assert!(err.is_retriable(), "{body}");
        }
        let forbidden = SyncError::from_http_error(403, body("FORBIDDEN"));
        assert!(matches!(forbidden, SyncError::ClientError { retriable: false, .. }));
    }

    #[test]
    fn only_the_server_itself_can_say_that_something_is_gone() {
        let ours = r#"{"errcode":"NOT_FOUND","error":"Not found"}"#;
        assert!(matches!(
            SyncError::from_http_error(404, ours.to_string()),
            SyncError::NotFound
        ));
        let proxys = SyncError::from_http_error(404, "<h1>404 Not Found</h1>".to_string());
        assert!(matches!(proxys, SyncError::ClientError { status: 404, .. }));
        let proxys = SyncError::from_http_error(410, "<h1>410 Gone</h1>".to_string());
        assert!(matches!(proxys, SyncError::ClientError { status: 410, .. }));
    }

    #[test]
    fn test_from_http_error_400_fk_violation_detected() {
        let body = "list 018f4e6b-0000-7000-8000-000000000001 does not exist".to_string();
        let err = SyncError::from_http_error(400, body);
        assert!(
            matches!(err, SyncError::ForeignKeyViolation { .. }),
            "400 with FK language should produce ForeignKeyViolation"
        );
    }

    #[test]
    fn test_from_http_error_400_fk_violation_extracts_uuid() {
        let list_id = uuid::Uuid::parse_str("018f4e6b-0000-7000-8000-000000000001").unwrap();
        let body = format!("list {} does not exist", list_id);
        let err = SyncError::from_http_error(400, body);
        match err {
            SyncError::ForeignKeyViolation { missing_list_id, .. } => {
                assert_eq!(missing_list_id, Some(list_id));
            }
            _ => panic!("expected ForeignKeyViolation"),
        }
    }

    #[test]
    fn test_from_http_error_408_is_retriable() {
        let err = SyncError::from_http_error(408, "request timeout".to_string());
        assert!(err.is_retriable(), "408 Request Timeout should be retriable");
    }

    #[test]
    fn test_from_http_error_429_is_retriable() {
        let err = SyncError::from_http_error(429, "too many requests".to_string());
        assert!(err.is_retriable(), "429 Too Many Requests should be retriable");
    }

    #[test]
    fn test_from_http_error_400_not_retriable() {
        let err = SyncError::from_http_error(400, "bad request".to_string());
        assert!(!err.is_retriable(), "plain 400 should not be retriable");
    }

    #[test]
    fn test_from_http_error_500_is_server_error_and_retriable() {
        let err = SyncError::from_http_error(500, "internal server error".to_string());
        assert!(matches!(err, SyncError::ServerError { status: 500, .. }));
        assert!(err.is_retriable());
    }

    // --- SyncError::user_message and Display ---

    #[test]
    fn test_network_error_user_message_contains_detail() {
        let err = SyncError::Network("DNS failure".to_string());
        assert!(err.user_message().contains("DNS failure"));
    }

    #[test]
    fn test_server_error_user_message_contains_status() {
        let err = SyncError::ServerError {
            status: 502,
            message: "bad gateway".to_string(),
        };
        assert!(err.user_message().contains("502"));
    }

    #[test]
    fn test_display_delegates_to_user_message() {
        let err = SyncError::Network("timeout".to_string());
        let display = format!("{}", err);
        assert_eq!(display, err.user_message());
    }

    // Before fix: sync_mutations always set device_id: None in SyncRequestPayload,
    // so the server could not attribute HTTP-synced mutations to a specific client.
    // After fix: device_id is threaded through SyncService::sync() → SyncRequest::Sync
    // → sync_mutations() → SyncRequestPayload as Some(device_id).
    //
    // This test verifies the payload correctly serializes device_id when present,
    // and that None (old behavior) produces a different result.
    // It would fail before the fix if asserted against the actual sync call site,
    // where device_id: None was hardcoded.
    #[test]
    fn test_sync_request_payload_includes_device_id() {
        let device_id = "device-abc-123".to_string();

        let payload = SyncRequest {
            mutations: vec![],
            since: None,
            device_id: Some(device_id.clone()),
            protocol: shared::PROTOCOL_VERSION,
        };

        let json = serde_json::to_string(&payload).unwrap();
        assert!(
            json.contains("device-abc-123"),
            "device_id should appear in serialized sync payload, got: {}",
            json
        );
        assert!(json.contains("\"device_id\""), "JSON key 'device_id' must be present");
    }

    #[test]
    fn test_sync_request_payload_old_behavior_had_null_device_id() {
        // Documents what the payload looked like before the fix.
        let payload = SyncRequest {
            mutations: vec![],
            since: None,
            device_id: None,
            protocol: shared::PROTOCOL_VERSION,
        };

        let json = serde_json::to_string(&payload).unwrap();
        assert!(
            json.contains("\"device_id\":null"),
            "None device_id should serialize as null (old behavior), got: {}",
            json
        );
    }

    /// `shared::Item` must deserialise from the JSON that the backend's
    /// `GET /api/items` returns.  The backend includes `created_at` in
    /// each object; `shared::Item` has no such field.  Serde's default
    /// behaviour ignores unknown fields, so the extra key must be silently
    /// dropped.
    ///
    /// Would fail to compile before the fix because the `fetch_all_items()`
    /// function called `.map(Item::from)` on the intermediate local `DbItem`
    /// type — there was no path to deserialise `shared::Item` directly.
    /// After the fix, the intermediate type is gone and this test documents
    /// the deserialization contract.
    #[test]
    fn test_shared_item_deserialises_from_backend_json() {
        // Simulate the JSON shape the backend sends for one item (includes
        // `created_at` which `shared::Item` does not have).
        let json = r#"{
            "id": "018f4e6b-0000-7000-8000-000000000001",
            "list_id": "018f4e6b-0000-7000-8000-000000000002",
            "title": "Milk",
            "completed": false,
            "position": "a0",
            "created_at": 1700000000000,
            "updated_at": 1700000001000
        }"#;

        let item: Item = serde_json::from_str(json)
            .expect("shared::Item should deserialise from backend JSON with extra created_at field");

        assert_eq!(item.title, "Milk");
        assert!(!item.completed);
        assert_eq!(item.position, "a0");
        assert_eq!(item.updated_at, 1700000001000);
    }

    #[test]
    fn test_from_http_error_reads_errcode_bodies() {
        let deleted = SyncError::from_http_error(410, r#"{"errcode":"LIST_DELETED","error":"gone"}"#.into());
        assert!(matches!(deleted, SyncError::ListDeleted));
        assert!(!deleted.is_retriable());

        let revoked = SyncError::from_http_error(403, r#"{"errcode":"TOKEN_REVOKED","error":"revoked"}"#.into());
        match revoked {
            SyncError::TokenAuthenticationFailed { message } => assert_eq!(message, "revoked"),
            other => panic!("unexpected {other:?}"),
        }

        let bad = SyncError::from_http_error(400, r#"{"errcode":"BAD_REQUEST","error":"nope"}"#.into());
        match bad {
            SyncError::ClientError { message, .. } => assert_eq!(message, "nope"),
            other => panic!("unexpected {other:?}"),
        }
    }
}
