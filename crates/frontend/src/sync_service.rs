use crate::app_config::FrontendConfig;
use crate::log_debug;
use serde::Deserialize;
use shared::{CreateListRequest, List, Mutation, SyncRequest, SyncResponse};
use sync_core::Refusal;
use uuid::Uuid;
use web_sys::console;

/// Why a request failed.
#[derive(Debug, Clone)]
pub enum SyncError {
    /// No answer.
    Network(String),
    /// A success, but not with the body our server sends.
    Unreadable(String),
    /// An error status. Only our server's errors have an `errcode`.
    Http {
        status: u16,
        errcode: Option<String>,
        message: String,
    },
    /// The change was not sent, because the list is read-only here.
    ReadOnly,
}

impl SyncError {
    pub fn refusal(&self) -> Refusal {
        match self {
            SyncError::Network(_) | SyncError::Unreadable(_) => Refusal::Retry,
            SyncError::Http { status, errcode, .. } => Refusal::from_http(*status, errcode.as_deref()),
            SyncError::ReadOnly => Refusal::ReadOnly,
        }
    }

    /// Returns a user-friendly error message
    pub fn user_message(&self) -> String {
        let (status, errcode, message) = match self {
            SyncError::Network(msg) => return format!("Network error: {msg}"),
            SyncError::Unreadable(msg) => return format!("Data format error: {msg}. App may need updating."),
            SyncError::Http {
                status,
                errcode,
                message,
            } => (*status, errcode.as_deref(), message.as_str()),
            SyncError::ReadOnly => (403, None, ""),
        };
        match self.refusal() {
            Refusal::ReadOnly => {
                "This list is shared with you as read only, so your changes to it were not saved.".to_string()
            }
            Refusal::ListDeleted if errcode == Some("NOT_FOUND") => "The server could not find this.".to_string(),
            Refusal::ListDeleted => "This list was deleted on another device.".to_string(),
            Refusal::NoAccess => format!(
                "Access to this list was removed ({message}). Your copy stays on this device but no longer syncs; ask for a new share link."
            ),
            Refusal::NotRecognised => format!("The server did not accept this device's access: {message}"),
            Refusal::Invalid => format!("Sync error: {message}"),
            Refusal::Retry if errcode == Some("PROTOCOL_UNSUPPORTED") => {
                "The server is being updated; changes will sync shortly.".to_string()
            }
            Refusal::Retry | Refusal::TooLarge => format!("Server error ({status}). Please try again later."),
        }
    }

    fn from_http_error(status: u16, body: String) -> Self {
        let (errcode, message) = parse_error_body(&body);
        SyncError::Http {
            status,
            errcode,
            message,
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

#[derive(Debug, Deserialize)]
struct RegisteredList {
    id: Uuid,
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
            .map_err(|e| SyncError::Unreadable(format!("JSON serialize error: {:?}", e)))?;
        let response = ok_or_error(request.send().await, "Failed to sync").await?;
        response
            .json()
            .await
            .map_err(|e| SyncError::Unreadable(format!("JSON parse error: {:?}", e)))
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
            .map_err(|e| SyncError::Unreadable(format!("JSON serialize error: {:?}", e)))?;
        let response = ok_or_error(request.send().await, "Failed to register list").await?;
        // A page from something in front of the server can be a success too.
        match response.json::<RegisteredList>().await {
            Ok(registered) if registered.id == list.id => Ok(()),
            other => Err(SyncError::Unreadable(format!("not the registered list: {other:?}"))),
        }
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
            .map_err(|e| SyncError::Unreadable(format!("JSON serialize error: {:?}", e)))?;
        let response = ok_or_error(request.send().await, "Failed to mint share token").await?;
        response
            .json()
            .await
            .map_err(|e| SyncError::Unreadable(format!("JSON parse error: {:?}", e)))
    }

    pub async fn token_info(&self, token: &str) -> Result<TokenInfo, SyncError> {
        let url = FrontendConfig::get().api_endpoint("tokens/info");
        let request = gloo_net::http::Request::get(&url).header("Authorization", &format!("Bearer {token}"));
        let response = ok_or_error(request.send().await, "Failed to look up token").await?;
        response
            .json()
            .await
            .map_err(|e| SyncError::Unreadable(format!("JSON parse error: {:?}", e)))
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
            .map_err(|e| SyncError::Unreadable(format!("JSON parse error: {:?}", e)))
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

    fn ours(status: u16, errcode: &str) -> SyncError {
        SyncError::from_http_error(status, format!(r#"{{"errcode":"{errcode}","error":"the reason"}}"#))
    }

    #[test]
    fn the_servers_errors_are_told_apart() {
        for (status, errcode, refusal, message) in [
            (400, "BAD_REQUEST", Refusal::Invalid, "Sync error: the reason"),
            (403, "FORBIDDEN", Refusal::Invalid, "Sync error: the reason"),
            (403, "INSUFFICIENT_PERMISSION", Refusal::ReadOnly, "read only"),
            (403, "TOKEN_REVOKED", Refusal::NoAccess, "removed (the reason)"),
            (403, "TOKEN_EXPIRED", Refusal::NoAccess, "removed (the reason)"),
            (403, "TOKEN_UNKNOWN", Refusal::NotRecognised, "did not accept"),
            (409, "LIST_TAKEN", Refusal::NoAccess, "removed"),
            (410, "LIST_DELETED", Refusal::ListDeleted, "deleted on another device"),
            (404, "NOT_FOUND", Refusal::ListDeleted, "could not find"),
            (400, "PROTOCOL_UNSUPPORTED", Refusal::Retry, "being updated"),
            (500, "DATABASE_ERROR", Refusal::Retry, "Server error (500)"),
        ] {
            let error = ours(status, errcode);
            assert_eq!(error.refusal(), refusal, "{errcode}");
            assert!(error.user_message().contains(message), "{error}");
        }
    }

    #[test]
    fn an_answer_from_something_else_is_no_verdict_and_not_shown() {
        for body in [
            "",
            "list 1 does not exist",
            "<h1>Forbidden</h1>",
            r#"{"error":"blocked"}"#,
            "[]",
        ] {
            for status in [400, 403, 404, 409, 410, 422, 429, 502] {
                let error = SyncError::from_http_error(status, body.to_string());
                assert_eq!(error.refusal(), Refusal::Retry, "{status} {body}");
                let shown = format!("Server error ({status}). Please try again later.");
                assert_eq!(error.to_string(), shown, "{body}");
            }
        }
        assert_eq!(SyncError::Unreadable("a page".into()).refusal(), Refusal::Retry);
        assert_eq!(SyncError::Network("no route".into()).refusal(), Refusal::Retry);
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
}
