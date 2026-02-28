use axum::{
    Json,
    extract::{
        Path, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures::{sink::SinkExt, stream::StreamExt};
use serde::Deserialize;
use shared::{Mutation, WsMessage};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// Resolve the list_id for a mutation so the broadcast can be routed to the
/// correct per-list channel. Must be called BEFORE applying the mutation because
/// `ItemDelete` removes the row from the database.
///
/// Returns `None` only if the item no longer exists (already deleted by a prior
/// mutation in the same batch — safe to skip broadcast in that case).
async fn resolve_list_id(state: &AppState, mutation: &Mutation) -> Option<Uuid> {
    match mutation {
        // List mutations: target_id IS the list_id
        Mutation::ListAdd(list) => Some(list.id),
        Mutation::ListUpdateName { id, .. } => Some(*id),
        Mutation::ListUpdatePosition { id, .. } => Some(*id),
        Mutation::ListDelete(id) => Some(*id),
        // ItemAdd carries its own list_id
        Mutation::ItemAdd(item) => Some(item.list_id),
        // Item update/delete mutations don't embed list_id: look it up
        Mutation::ItemUpdateTitle { id, .. }
        | Mutation::ItemSetComplete { id, .. }
        | Mutation::ItemUpdatePosition { id, .. }
        | Mutation::ItemDelete(id) => state.db.get_item_list_id(*id).await.ok().flatten(),
    }
}

use crate::{
    capability::{AuthError, create_token, list_tokens_for_list, require_write, revoke_token, verify_token_string},
    models::{
        CreateItemRequest, CreateListRequest, CreateTokenRequest, CreateTokenResponse, DbItem, DbList, SyncRequest,
        SyncResponse, TokenInfoResponse, UpdateItemRequest,
    },
    state::AppState,
};

/// Query parameter for token extraction
#[derive(Deserialize)]
pub struct TokenQuery {
    pub token: String,
}

/// Error type for handlers
#[derive(Debug)]
pub enum ApiError {
    Database(anyhow::Error),
    NotFound,
    BadRequest(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::Database(e) => {
                error!("Database error: {}", e);
                (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response()
            }
            ApiError::NotFound => (StatusCode::NOT_FOUND, "Not found").into_response(),
            ApiError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError::Database(e)
    }
}

/// GET /api/items - Get all items
pub async fn get_items(State(state): State<AppState>) -> Result<Json<Vec<DbItem>>, ApiError> {
    let items = state.db.get_all_items().await?;
    Ok(Json(items))
}

/// GET /api/lists - Get all lists
pub async fn get_lists(State(state): State<AppState>) -> Result<Json<Vec<DbList>>, ApiError> {
    let lists = state.db.get_all_lists().await?;
    Ok(Json(lists))
}

/// POST /api/lists - Create a new list
pub async fn create_list(
    State(state): State<AppState>,
    Json(req): Json<CreateListRequest>,
) -> Result<Json<DbList>, ApiError> {
    // Check if list already exists (idempotency)
    if let Some(existing) = state.db.get_list(req.id).await? {
        tracing::debug!(list_id = %req.id, "List already exists, returning existing");
        return Ok(Json(existing));
    }

    let list = DbList {
        id: req.id,
        name: req.name,
        created_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
        position: req.position,
        is_default: req.is_default,
    };

    state.db.create_list(&list).await?;
    tracing::info!(list_id = %list.id, name = %list.name, "Created list");

    Ok(Json(list))
}

/// POST /api/items - Create a new item
pub async fn create_item(
    State(state): State<AppState>,
    Json(req): Json<CreateItemRequest>,
) -> Result<Json<DbItem>, ApiError> {
    // Get or create the default list (only creates if none exists)
    let default_list = state.db.ensure_default_list_for_legacy_api().await?;

    // Get the highest position for items in the default list
    let items = state.db.get_items_for_list(default_list.id).await?;
    let max_position = items.iter().map(|i| i.position).fold(0.0, f64::max);

    let now = chrono::Utc::now().timestamp_millis();
    let item = DbItem {
        id: Uuid::new_v4(),
        list_id: default_list.id,
        title: req.title,
        completed: false,
        position: max_position + 1.0,
        created_at: now,
        updated_at: now,
    };
    state.db.create_item(&item).await?;

    // Log mutation and broadcast using unified mutation system
    let mutation = Mutation::ItemAdd(item.to_item());
    let timestamp = chrono::Utc::now().timestamp_millis();
    state.db.log_unified_mutation(&mutation, timestamp, "api", 0).await?;
    state.broadcast_to_list(default_list.id, mutation);

    Ok(Json(item))
}

/// POST /api/items/:id - Update an item
pub async fn update_item(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateItemRequest>,
) -> Result<Json<DbItem>, ApiError> {
    let mut item = state.db.get_item(id).await?.ok_or(ApiError::NotFound)?;

    let mut mutations = Vec::new();
    let now = chrono::Utc::now().timestamp_millis();

    if let Some(title) = req.title {
        item.title = title.clone();
        item.updated_at = now;
        mutations.push(Mutation::ItemUpdateTitle {
            id,
            title,
            updated_at: now,
        });
    }

    if let Some(completed) = req.completed
        && item.completed != completed
    {
        item.completed = completed;
        item.updated_at = now;
        mutations.push(Mutation::ItemSetComplete {
            id,
            completed,
            updated_at: now,
        });
    }

    if let Some(position) = req.position
        && (item.position - position).abs() > 0.0001
    {
        item.position = position;
        item.updated_at = now;
        mutations.push(Mutation::ItemUpdatePosition {
            id,
            position,
            updated_at: now,
        });
    }

    state.db.update_item(&item).await?;

    // Log and broadcast mutations using unified mutation system
    for (idx, mutation) in mutations.iter().enumerate() {
        state.db.log_unified_mutation(mutation, now, "api", idx as i64).await?;
        state.broadcast_to_list(item.list_id, mutation.clone());
    }

    Ok(Json(item))
}

/// DELETE /api/items/:id - Delete an item
pub async fn delete_item(State(state): State<AppState>, Path(id): Path<Uuid>) -> Result<StatusCode, ApiError> {
    // Resolve list_id BEFORE deleting: the row is gone after delete_item().
    let list_id = state.db.get_item_list_id(id).await?;

    state.db.delete_item(id).await?;

    // Log mutation and broadcast using unified mutation system
    let mutation = Mutation::ItemDelete(id);
    let timestamp = chrono::Utc::now().timestamp_millis();
    state.db.log_unified_mutation(&mutation, timestamp, "api", 0).await?;
    if let Some(list_id) = list_id {
        state.broadcast_to_list(list_id, mutation);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/sync - Sync mutations with server
pub async fn sync_mutations(
    State(state): State<AppState>,
    Json(req): Json<SyncRequest>,
) -> Result<Json<SyncResponse>, ApiError> {
    tracing::info!("📥 Sync request with {} mutations", req.mutations.len());

    // Apply client mutations to server using unified mutation system
    // Mutations should already be dependency-ordered (lists before items) by frontend
    for (idx, mutation) in req.mutations.iter().enumerate() {
        tracing::debug!(
            "Processing mutation {}/{}: {} (target: {})",
            idx + 1,
            req.mutations.len(),
            mutation.mutation_type(),
            mutation.target_id()
        );

        // Resolve list_id BEFORE applying: ItemDelete removes the row from the DB,
        // so we must capture its list_id while it still exists.
        let list_id = resolve_list_id(&state, mutation).await;

        // Use the unified apply_mutation() which handles:
        // - Idempotency (INSERT OR IGNORE, tombstone checking)
        // - Foreign key validation (list existence for items)
        // - Cascade deletes (via FK constraints)
        // - Mutation logging (audit trail)
        // - Tombstone checking (prevents resurrection)
        let timestamp = chrono::Utc::now().timestamp_millis();
        let device_id = req.device_id.as_deref().unwrap_or("unknown");
        let sequence_number = idx as i64; // Use mutation index as sequence number

        match state
            .db
            .apply_mutation(mutation, timestamp, device_id, sequence_number)
            .await
        {
            Ok(_) => {
                tracing::info!(
                    mutation_type = mutation.mutation_type(),
                    target_id = %mutation.target_id(),
                    source = "http_sync",
                    "✅ Applied mutation"
                );
                // Broadcast to WebSocket clients (only if we know the list_id)
                if let Some(list_id) = list_id {
                    state.broadcast_to_list(list_id, mutation.clone());
                }
            }
            Err(e) => {
                // Foreign key errors and other failures
                tracing::error!(
                    mutation_type = mutation.mutation_type(),
                    target_id = %mutation.target_id(),
                    error = %e,
                    source = "http_sync",
                    "❌ Failed to apply mutation"
                );
                // Return error to client so they can handle it
                return Err(ApiError::BadRequest(e.to_string()));
            }
        }
    }

    // Get mutations from server since client's last sync
    let last_sync = req.last_sync_timestamp.unwrap_or(0);
    let mutation_tuples = state.db.get_mutations_since_unified(last_sync).await?;

    // Extract just the mutations (discard metadata for now)
    let mutations: Vec<Mutation> = mutation_tuples
        .into_iter()
        .map(|(mutation, _ts, _device, _seq)| mutation)
        .collect();

    let timestamp = chrono::Utc::now().timestamp_millis();

    tracing::info!(
        "📤 Sync response with {} mutations (since timestamp {})",
        mutations.len(),
        last_sync
    );

    Ok(Json(SyncResponse { mutations, timestamp }))
}

/// GET /api/ws - WebSocket endpoint for real-time sync
pub async fn websocket_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(|socket| handle_websocket(socket, state))
}

async fn handle_websocket(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();
    let mut mutation_rx = state.subscribe_mutations();

    // Create channel for sending messages back from recv task
    let (response_tx, mut response_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();

    let ws_clients = state.ws_connect();
    let total_mutations = state.mutation_count.load(std::sync::atomic::Ordering::Relaxed);
    info!(ws_clients, total_mutations, "WebSocket client connected");

    // Spawn task to forward mutations and responses to client
    let mut send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                // Forward unified mutations to client
                result = mutation_rx.recv() => {
                    match result {
                        Ok((_list_id, mutation)) => {
                            // _list_id will be used in 6.3 to filter by authorized lists.
                            // For now (6.1) all mutations are forwarded to all clients.
                            let msg = WsMessage::UnifiedMutation {
                                mutation,
                                timestamp: shared::current_timestamp_ms(),
                                device_id: "server".to_string(),
                                sequence_number: 0,
                            };
                            if let Ok(json) = serde_json::to_string(&msg)
                                && sender.send(Message::Text(json.into())).await.is_err()
                            {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            // The broadcast buffer overflowed; this client missed n mutations.
                            // Tell it to recover via a full HTTP sync, then keep the WS alive.
                            let queue_depth = mutation_rx.len();
                            warn!(
                                missed_mutations = n,
                                queue_depth,
                                "Broadcast channel lagged: client will resync via HTTP"
                            );
                            let msg = WsMessage::ResyncRequired { missed: n };
                            if let Ok(json) = serde_json::to_string(&msg)
                                && sender.send(Message::Text(json.into())).await.is_err()
                            {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }
                // Send responses (like pong)
                Some(msg) = response_rx.recv() => {
                    if sender.send(msg).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Handle incoming messages from client
    let recv_state = state.clone();
    let mut recv_task = tokio::spawn(async move {
        while let Some(Ok(msg)) = receiver.next().await {
            match msg {
                Message::Text(text) => {
                    debug!("Received WebSocket message: {}", text);

                    if let Ok(ws_msg) = serde_json::from_str::<WsMessage>(&text) {
                        match ws_msg {
                            WsMessage::Ping => {
                                // Send pong response
                                let pong = WsMessage::Pong;
                                if let Ok(json) = serde_json::to_string(&pong) {
                                    let _ = response_tx.send(Message::Text(json.into()));
                                }
                            }
                            WsMessage::UnifiedMutation {
                                mutation,
                                timestamp,
                                device_id,
                                sequence_number,
                            } => {
                                debug!("Received unified mutation: {:?}", mutation.mutation_type());

                                // Resolve list_id BEFORE applying: ItemDelete removes the row.
                                let list_id = resolve_list_id(&recv_state, &mutation).await;

                                // Process unified mutation
                                match process_unified_mutation(
                                    &recv_state,
                                    &mutation,
                                    timestamp,
                                    &device_id,
                                    sequence_number,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        // Broadcast to other clients (only if list_id is known)
                                        if let Some(list_id) = list_id {
                                            recv_state.broadcast_to_list(list_id, mutation);
                                        }
                                    }
                                    Err(e) => {
                                        // Don't broadcast mutations that failed to apply
                                        warn!("Rejected unified mutation: {}", e);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    // Wait for either task to finish
    tokio::select! {
        _ = &mut send_task => {
            recv_task.abort();
        }
        _ = &mut recv_task => {
            send_task.abort();
        }
    }

    let ws_clients = state.ws_disconnect();
    info!(ws_clients, "WebSocket client disconnected");
}

/// Process a unified mutation received from a WebSocket client
/// Uses the unified mutation system with proper logging, tombstone checking, and cascade deletes
async fn process_unified_mutation(
    state: &AppState,
    mutation: &Mutation,
    timestamp: i64,
    device_id: &str,
    sequence_number: i64,
) -> anyhow::Result<()> {
    tracing::info!(
        mutation_type = mutation.mutation_type(),
        target_id = %mutation.target_id(),
        timestamp,
        device_id,
        sequence_number,
        source = "websocket",
        "Processing unified mutation"
    );

    // Use the unified apply_mutation method which handles:
    // - Tombstone checking (prevents resurrection of deleted lists)
    // - Cascade deletes (via ON DELETE CASCADE)
    // - Idempotent application (INSERT OR IGNORE, duplicate checks)
    // - Mutation logging (audit trail)
    state
        .db
        .apply_mutation(mutation, timestamp, device_id, sequence_number)
        .await?;

    tracing::info!(
        mutation_type = mutation.mutation_type(),
        target_id = %mutation.target_id(),
        source = "websocket",
        "✅ Applied unified mutation"
    );

    Ok(())
}

// ============================================================================
// Capability Token Management Handlers
// ============================================================================

/// POST /api/lists/{list_id}/tokens - Create a new capability token for a list
///
/// Bootstrap behavior: If NO tokens exist for the list yet, this endpoint allows
/// unauthenticated token creation (giving the list creator their first token).
/// After the first token exists, only write tokens can create additional tokens.
pub async fn create_list_token(
    State(state): State<AppState>,
    Path(list_id): Path<Uuid>,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<CreateTokenResponse>, ApiError> {
    // Verify list exists
    let _list = state.db.get_list(list_id).await?.ok_or(ApiError::NotFound)?;

    // Parse permission
    let permission = req
        .permission
        .parse::<shared::Permission>()
        .map_err(|_| ApiError::BadRequest("Invalid permission".to_string()))?;

    // Check if any tokens exist for this list
    let existing_tokens = list_tokens_for_list(state.db.pool(), list_id).await?;

    if !existing_tokens.is_empty() {
        // Tokens exist - require authentication with write permission
        // This prevents unauthorized token creation after bootstrap
        return Err(ApiError::BadRequest(
            "Tokens already exist. Use authenticated endpoint with write permission.".to_string(),
        ));
    }

    // Bootstrap case: create first token without authentication
    tracing::info!(
        list_id = %list_id,
        permission = %permission.as_str(),
        "Creating bootstrap token (first token for list)"
    );

    let token = create_token(
        state.db.pool(),
        list_id,
        permission,
        req.expires_at,
        req.device_id.clone(),
    )
    .await?;

    Ok(Json(CreateTokenResponse {
        token: token.token,
        list_id,
        permission: permission.as_str().to_string(),
        created_at: shared::current_timestamp_ms(),
        expires_at: req.expires_at,
    }))
}

/// POST /api/lists/{list_id}/tokens/authorized - Create token with authentication
///
/// Requires an existing write token for the list.
pub async fn create_list_token_authenticated(
    State(state): State<AppState>,
    Path(list_id): Path<Uuid>,
    Query(token_query): Query<TokenQuery>,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<CreateTokenResponse>, AuthError> {
    // Verify token
    let token_info = verify_token_string(&token_query.token, state.db.pool()).await?;

    // Verify the token grants access to this list
    if token_info.list_id != list_id {
        return Err(AuthError::InvalidToken);
    }

    // Require write permission to create new tokens
    require_write(&token_info)?;

    // Parse permission for new token
    let permission = req
        .permission
        .parse::<shared::Permission>()
        .map_err(|_| AuthError::InternalError)?; // Invalid permission in request

    tracing::info!(
        list_id = %list_id,
        permission = %permission.as_str(),
        "Creating new token (authenticated)"
    );

    let token = create_token(
        state.db.pool(),
        list_id,
        permission,
        req.expires_at,
        req.device_id.clone(),
    )
    .await
    .map_err(|_| AuthError::InternalError)?;

    Ok(Json(CreateTokenResponse {
        token: token.token,
        list_id,
        permission: permission.as_str().to_string(),
        created_at: shared::current_timestamp_ms(),
        expires_at: req.expires_at,
    }))
}

/// DELETE /api/tokens/revoke - Revoke a capability token
///
/// The token to revoke is passed via query parameter.
/// This allows self-revocation (useful for "sign out" or security purposes).
pub async fn revoke_list_token(
    State(state): State<AppState>,
    Query(token_query): Query<TokenQuery>,
) -> Result<StatusCode, AuthError> {
    // Verify token
    let token_info = verify_token_string(&token_query.token, state.db.pool()).await?;

    // Require write permission to revoke tokens
    require_write(&token_info)?;

    // Revoke the token
    revoke_token(state.db.pool(), &token_query.token)
        .await
        .map_err(|_| AuthError::InternalError)?;

    tracing::info!(list_id = %token_info.list_id, "Token revoked");

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/tokens/info - Get information about a capability token
///
/// Used for share link previews - shows which list the token grants access to.
/// The token itself is passed via query parameter.
pub async fn get_token_info(
    State(state): State<AppState>,
    Query(token_query): Query<TokenQuery>,
) -> Result<Json<TokenInfoResponse>, AuthError> {
    // Verify token
    let token_info = verify_token_string(&token_query.token, state.db.pool()).await?;

    // Get list details
    let list = state
        .db
        .get_list(token_info.list_id)
        .await
        .map_err(|_| AuthError::InternalError)?
        .ok_or(AuthError::InvalidToken)?;

    Ok(Json(TokenInfoResponse {
        list_id: token_info.list_id,
        list_name: list.name,
        permission: token_info.permission.as_str().to_string(),
        created_at: token_info.created_at,
        expires_at: token_info.expires_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    /// `BadRequest` must produce HTTP 400 with the exact caller-supplied message
    /// in the response body.
    ///
    /// Before the fix this path called `msg.leak()` to coerce the owned `String`
    /// into `&'static str`, permanently leaking the allocation.  The observable
    /// status and body were correct but every unique error string leaked memory.
    /// After the fix the owned `String` is used directly and is properly freed.
    #[tokio::test]
    async fn test_api_error_bad_request_status_and_body() {
        let response = ApiError::BadRequest("invalid input".to_string()).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], b"invalid input");
    }

    /// A distinct message must produce a distinct body — this catches any
    /// accidental static-string substitution that would hide per-call messages.
    #[tokio::test]
    async fn test_api_error_bad_request_preserves_message() {
        let msg = "list_id must be a valid UUID".to_string();
        let response = ApiError::BadRequest(msg.clone()).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, msg.as_bytes());
    }

    #[tokio::test]
    async fn test_api_error_not_found_status() {
        let response = ApiError::NotFound.into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_api_error_database_status() {
        let response = ApiError::Database(anyhow::anyhow!("connection refused")).into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
