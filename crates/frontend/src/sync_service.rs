use crate::app_config::FrontendConfig;
use crate::log_debug;
use futures::{StreamExt, channel::mpsc};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::{Deserialize, Serialize};
use shared::{Item, Mutation};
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

    /// Token authentication failure (revoked, expired, or invalid)
    /// Sync will fail but local operations continue
    TokenAuthenticationFailed { message: String },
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
                format!("Sync disabled: {}. Local edits will continue working.", message)
            }
        }
    }

    /// Parse HTTP status and body into appropriate error type
    fn from_http_error(status: u16, body: String) -> Self {
        // Check for token authentication failure
        if status == 403 {
            return SyncError::TokenAuthenticationFailed {
                message: if body.is_empty() {
                    "Token revoked or expired".to_string()
                } else {
                    body
                },
            };
        }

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
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.user_message())
    }
}

#[derive(Debug, Serialize)]
struct SyncRequestPayload {
    mutations: Vec<Mutation>,
    last_sync_timestamp: Option<i64>,
    device_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SyncResponsePayload {
    mutations: Vec<Mutation>,
    timestamp: i64,
}

pub enum SyncRequest {
    Sync {
        mutations: Vec<Mutation>,
        token: Option<String>,
        device_id: String,
    },
    GetAll,
}

pub enum SyncResponse {
    Mutations(Result<Vec<Mutation>, SyncError>),
    AllItems(Result<Vec<Item>, SyncError>),
}

#[derive(Clone, Copy)]
pub struct SyncService {
    sender: StoredValue<mpsc::UnboundedSender<(SyncRequest, mpsc::UnboundedSender<SyncResponse>)>>,
    /// Tracks the last successful sync with server to enable incremental sync
    /// (only fetch mutations since this timestamp). Updated via RwSignal methods.
    #[allow(dead_code)] // False positive: accessed via get_untracked() and set()
    last_sync_timestamp: RwSignal<Option<i64>>,
}

impl SyncService {
    pub fn new() -> Self {
        let (tx, mut rx) = mpsc::unbounded::<(SyncRequest, mpsc::UnboundedSender<SyncResponse>)>();
        let sender = StoredValue::new(tx);
        let last_sync_timestamp = RwSignal::new(None);

        spawn_local({
            async move {
                while let Some((req, resp_tx)) = rx.next().await {
                    match req {
                        SyncRequest::GetAll => {
                            log_debug!("Fetching all items from server...");

                            let result = fetch_all_items().await;

                            match &result {
                                Ok(_items) => {
                                    log_debug!("✅ Successfully received {} items from server", _items.len());
                                    // Update last_sync_timestamp to now so subsequent syncs
                                    // only fetch new mutations
                                    let now = shared::current_timestamp_ms();
                                    last_sync_timestamp.set(Some(now));
                                    log_debug!("Updated last_sync_timestamp to {}", now);
                                }
                                Err(_e) => {
                                    log_debug!("❌ ERROR fetching items: {} (retriable: {})", _e, _e.is_retriable());
                                }
                            }

                            let _ = resp_tx.unbounded_send(SyncResponse::AllItems(result));
                        }
                        SyncRequest::Sync {
                            mutations,
                            token,
                            device_id,
                        } => {
                            log_debug!("Syncing {} mutations to server...", mutations.len());

                            let last_sync = last_sync_timestamp.get_untracked();
                            let result = sync_mutations(mutations, last_sync, token, device_id).await;

                            match &result {
                                Ok((_server_mutations, new_timestamp)) => {
                                    log_debug!(
                                        "✅ Sync successful: received {} mutations from server",
                                        _server_mutations.len()
                                    );
                                    last_sync_timestamp.set(Some(*new_timestamp));
                                }
                                Err(_e) => {
                                    log_debug!("❌ Sync failed: {} (retriable: {})", _e, _e.is_retriable());
                                }
                            }

                            let _ =
                                resp_tx.unbounded_send(SyncResponse::Mutations(result.map(|(mutations, _)| mutations)));
                        }
                    }
                }
            }
        });

        Self {
            sender,
            last_sync_timestamp,
        }
    }

    pub fn fetch_all(&self, callback: impl FnOnce(Result<Vec<Item>, SyncError>) + 'static) {
        self.sender.with_value(|tx| {
            let tx = tx.clone();
            spawn_local(async move {
                let (resp_tx, mut resp_rx) = mpsc::unbounded();
                let _ = tx.unbounded_send((SyncRequest::GetAll, resp_tx));

                if let Some(SyncResponse::AllItems(result)) = resp_rx.next().await {
                    callback(result);
                }
            });
        });
    }

    pub fn sync(
        &self,
        mutations: Vec<Mutation>,
        token: Option<String>,
        device_id: String,
        callback: impl FnOnce(Result<Vec<Mutation>, SyncError>) + 'static,
    ) {
        self.sender.with_value(|tx| {
            let tx = tx.clone();
            spawn_local(async move {
                let (resp_tx, mut resp_rx) = mpsc::unbounded();
                let _ = tx.unbounded_send((
                    SyncRequest::Sync {
                        mutations,
                        token,
                        device_id,
                    },
                    resp_tx,
                ));

                if let Some(SyncResponse::Mutations(result)) = resp_rx.next().await {
                    callback(result);
                }
            });
        });
    }
}

async fn fetch_all_items() -> Result<Vec<Item>, SyncError> {
    let config = FrontendConfig::get();
    let url = config.api_endpoint("items");

    let response = gloo_net::http::Request::get(&url).send().await.map_err(|e| {
        let error = format!(
            "Failed to fetch items from {}: {:?}. Make sure the backend is running at: {}",
            url, e, config.api_url
        );
        console::error_1(&error.clone().into());
        SyncError::Network(error)
    })?;

    if !response.ok() {
        let status = response.status();
        let body = response.text().await.unwrap_or_else(|_| format!("HTTP {}", status));
        console::error_1(&format!("❌ HTTP error: {}", body).into());
        return Err(SyncError::from_http_error(status, body));
    }

    let items: Vec<Item> = response
        .json()
        .await
        .map_err(|e| SyncError::SerializationError(format!("JSON parse error: {:?}", e)))?;

    Ok(items)
}

async fn sync_mutations(
    mutations: Vec<Mutation>,
    last_sync_timestamp: Option<i64>,
    token: Option<String>,
    device_id: String,
) -> Result<(Vec<Mutation>, i64), SyncError> {
    let config = FrontendConfig::get();
    let mut url = config.api_endpoint("sync");

    // Append token as query parameter if provided
    if let Some(token) = token {
        url = format!("{}?token={}", url, token);
        log_debug!("🔑 Including token in sync request");
    }

    let request = SyncRequestPayload {
        mutations,
        last_sync_timestamp,
        device_id: Some(device_id),
    };

    let response = gloo_net::http::Request::post(&url)
        .json(&request)
        .map_err(|e| SyncError::SerializationError(format!("JSON serialize error: {:?}", e)))?
        .send()
        .await
        .map_err(|e| {
            let error = format!(
                "Failed to sync with {}: {:?}. Make sure the backend is running at: {}",
                url, e, config.api_url
            );
            console::error_1(&error.clone().into());
            SyncError::Network(error)
        })?;

    if !response.ok() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        log_debug!("❌ HTTP {} error: {}", status, body);
        return Err(SyncError::from_http_error(status, body));
    }

    let sync_response: SyncResponsePayload = response
        .json()
        .await
        .map_err(|e| SyncError::SerializationError(format!("JSON parse error: {:?}", e)))?;

    Ok((sync_response.mutations, sync_response.timestamp))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn test_from_http_error_403_is_token_auth_failed() {
        let err = SyncError::from_http_error(403, "Token revoked".to_string());
        assert!(
            matches!(err, SyncError::TokenAuthenticationFailed { .. }),
            "403 should produce TokenAuthenticationFailed"
        );
    }

    #[test]
    fn test_from_http_error_403_empty_body_uses_default_message() {
        let err = SyncError::from_http_error(403, "".to_string());
        match err {
            SyncError::TokenAuthenticationFailed { message } => {
                assert_eq!(message, "Token revoked or expired");
            }
            _ => panic!("expected TokenAuthenticationFailed"),
        }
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

        let payload = SyncRequestPayload {
            mutations: vec![],
            last_sync_timestamp: None,
            device_id: Some(device_id.clone()),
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
        let payload = SyncRequestPayload {
            mutations: vec![],
            last_sync_timestamp: None,
            device_id: None, // This was the hardcoded value before the fix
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
            "position": 1.0,
            "created_at": 1700000000000,
            "updated_at": 1700000001000
        }"#;

        let item: Item = serde_json::from_str(json)
            .expect("shared::Item should deserialise from backend JSON with extra created_at field");

        assert_eq!(item.title, "Milk");
        assert!(!item.completed);
        assert_eq!(item.position, 1.0);
        assert_eq!(item.updated_at, 1700000001000);
    }
}
