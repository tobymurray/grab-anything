use axum::{
    Json,
    extract::{
        Path, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::{
    sink::SinkExt,
    stream::{SplitSink, SplitStream, StreamExt},
};
use shared::{Mutation, WsMessage};
use std::{collections::HashSet, sync::Arc};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::{
    capability::{
        AuthError, ExtractToken, TokenQuery, create_token, list_tokens_for_list, raw_token, require_write,
        revoke_token, verify_token, verify_token_string,
    },
    models::{
        CreateItemRequest, CreateListRequest, CreateTokenRequest, CreateTokenResponse, DbItem, DbList, SyncRequest,
        SyncResponse, TokenInfoResponse, UpdateItemRequest,
    },
    state::AppState,
};

/// Error type for handlers
#[derive(Debug)]
pub enum ApiError {
    Database(anyhow::Error),
    NotFound,
    BadRequest(String),
    Forbidden(String),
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
            ApiError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg).into_response(),
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError::Database(e)
    }
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::InvalidToken => ApiError::Forbidden("Invalid, expired, or revoked capability token".to_string()),
            AuthError::InsufficientPermission => {
                ApiError::Forbidden("Insufficient permissions for this operation".to_string())
            }
            AuthError::InternalError => ApiError::Database(anyhow::anyhow!("Auth internal error")),
        }
    }
}

/// GET /api/items - Get all items accessible to the token's list
///
/// With `BOOTSTRAP_AUTH=off` there is no token scope, so every item is returned.
pub async fn get_items(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
) -> Result<Json<Vec<DbItem>>, ApiError> {
    if !state.auth_required {
        return Ok(Json(state.db.get_all_items().await?));
    }
    let items = state.db.get_items_for_list(token.list_id).await?;
    Ok(Json(items))
}

/// GET /api/lists - Get the single list the token grants access to
///
/// With `BOOTSTRAP_AUTH=off` there is no token scope, so every list is returned.
pub async fn get_lists(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
) -> Result<Json<Vec<DbList>>, ApiError> {
    if !state.auth_required {
        return Ok(Json(state.db.get_all_lists().await?));
    }
    match state.db.get_list(token.list_id).await? {
        Some(list) => Ok(Json(vec![list])),
        None => Ok(Json(vec![])),
    }
}

/// POST /api/lists - Create a new list
pub async fn create_list(
    State(state): State<AppState>,
    Json(req): Json<CreateListRequest>,
) -> Result<Json<DbList>, ApiError> {
    shared::validate_text("list name", &req.name).map_err(ApiError::BadRequest)?;
    shared::validate_position("list position", req.position).map_err(ApiError::BadRequest)?;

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

/// POST /api/items - Create a new item in the token's list (requires write permission)
pub async fn create_item(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Json(req): Json<CreateItemRequest>,
) -> Result<Json<DbItem>, ApiError> {
    require_write(&token).map_err(ApiError::from)?;
    shared::validate_text("item title", &req.title).map_err(ApiError::BadRequest)?;
    if !state.auth_required {
        // Bypass mode has no list scope; the mutation-based /api/sync path is the
        // only way to create items without a token.
        return Err(ApiError::BadRequest(
            "POST /api/items needs a list-scoped token; use /api/sync with an ItemAdd mutation".to_string(),
        ));
    }

    // Get the highest position for items in token's list
    let items = state.db.get_items_for_list(token.list_id).await?;
    let max_position = items.iter().map(|i| i.position).fold(0.0, f64::max);

    let now = chrono::Utc::now().timestamp_millis();
    let item = DbItem {
        id: Uuid::new_v4(),
        list_id: token.list_id,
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
    state.broadcast_to_list(token.list_id, mutation);

    Ok(Json(item))
}

/// POST /api/items/:id - Update an item (requires write permission; token must own the item's list)
pub async fn update_item(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateItemRequest>,
) -> Result<Json<DbItem>, ApiError> {
    require_write(&token).map_err(ApiError::from)?;
    if let Some(title) = &req.title {
        shared::validate_text("item title", title).map_err(ApiError::BadRequest)?;
    }
    if let Some(position) = req.position {
        shared::validate_position("item position", position).map_err(ApiError::BadRequest)?;
    }

    let mut item = state.db.get_item(id).await?.ok_or(ApiError::NotFound)?;

    if state.auth_required && item.list_id != token.list_id {
        return Err(ApiError::Forbidden(
            "This token does not grant access to this item".to_string(),
        ));
    }

    let mut mutations = Vec::new();
    let now = chrono::Utc::now().timestamp_millis();

    let list_id = item.list_id;

    if let Some(title) = req.title {
        item.title = title.clone();
        item.updated_at = now;
        mutations.push(Mutation::ItemUpdateTitle {
            id,
            list_id,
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
            list_id,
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
            list_id,
            position,
            updated_at: now,
        });
    }

    state.db.update_item(&item).await?;

    // Log and broadcast mutations using unified mutation system
    for (idx, mutation) in mutations.iter().enumerate() {
        state.db.log_unified_mutation(mutation, now, "api", idx as i64).await?;
        state.broadcast_to_list(list_id, mutation.clone());
    }

    Ok(Json(item))
}

/// DELETE /api/items/:id - Delete an item (requires write permission; token must own the item's list)
pub async fn delete_item(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    require_write(&token).map_err(ApiError::from)?;

    // Read the item to check the token owns its list. delete_item() is a no-op
    // if the row is already gone, so a missing item is reported as NotFound.
    let item = state.db.get_item(id).await?.ok_or(ApiError::NotFound)?;
    let list_id = item.list_id;

    if state.auth_required && list_id != token.list_id {
        return Err(ApiError::Forbidden(
            "This token does not grant access to this item".to_string(),
        ));
    }

    state.db.delete_item(id).await?;

    let mutation = Mutation::ItemDelete { id, list_id };
    let timestamp = chrono::Utc::now().timestamp_millis();
    state.db.log_unified_mutation(&mutation, timestamp, "api", 0).await?;
    state.broadcast_to_list(list_id, mutation);

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/sync - Sync mutations with server (requires write permission)
///
/// Incoming mutations are validated against `token.list_id`: any mutation that
/// targets a different list is rejected with 403. Returned mutations are also
/// filtered to only those belonging to `token.list_id`.
pub async fn sync_mutations(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Json(req): Json<SyncRequest>,
) -> Result<Json<SyncResponse>, ApiError> {
    require_write(&token).map_err(ApiError::from)?;

    tracing::info!(
        "📥 Sync request with {} mutations for list {}",
        req.mutations.len(),
        token.list_id
    );

    // Apply client mutations to server using unified mutation system.
    // Mutations should already be dependency-ordered (lists before items) by frontend.
    for (idx, mutation) in req.mutations.iter().enumerate() {
        let list_id = mutation.list_id();

        if let Err(msg) = mutation.validate() {
            tracing::warn!(
                mutation_type = mutation.mutation_type(),
                target_id = %mutation.target_id(),
                error = %msg,
                "Rejected mutation: validation failed"
            );
            return Err(ApiError::BadRequest(msg));
        }

        if state.auth_required && list_id != token.list_id {
            tracing::warn!(
                mutation_type = mutation.mutation_type(),
                target_id = %mutation.target_id(),
                mutation_list = %list_id,
                token_list = %token.list_id,
                "Rejected mutation: list_id mismatch"
            );
            return Err(ApiError::Forbidden(format!(
                "Mutation targets list {list_id} but token grants access to {}",
                token.list_id
            )));
        }

        let timestamp = chrono::Utc::now().timestamp_millis();
        let device_id = req.device_id.as_deref().unwrap_or("unknown");
        let sequence_number = idx as i64;

        match state
            .db
            .apply_mutation(mutation, timestamp, device_id, sequence_number)
            .await
        {
            Ok(_) => {
                tracing::debug!(
                    mutation_type = mutation.mutation_type(),
                    target_id = %mutation.target_id(),
                    source = "http_sync",
                    "Applied mutation"
                );
                state.broadcast_to_list(list_id, mutation.clone());
            }
            Err(e) => {
                tracing::error!(
                    mutation_type = mutation.mutation_type(),
                    target_id = %mutation.target_id(),
                    error = %e,
                    source = "http_sync",
                    "Failed to apply mutation"
                );
                return Err(ApiError::BadRequest(e.to_string()));
            }
        }
    }

    // Return only the mutations for this list since the client's last sync
    // (every list when auth is bypassed — there is no scope to filter by).
    let last_sync = req.last_sync_timestamp.unwrap_or(0);
    let mutation_tuples = if state.auth_required {
        state
            .db
            .get_mutations_since_unified_for_list(last_sync, token.list_id)
            .await?
    } else {
        state.db.get_mutations_since_unified(last_sync).await?
    };

    let mutations: Vec<Mutation> = mutation_tuples
        .into_iter()
        .map(|(mutation, _ts, _device, _seq)| mutation)
        .collect();

    let timestamp = chrono::Utc::now().timestamp_millis();

    tracing::info!(
        "📤 Sync response with {} mutations (since timestamp {}) for list {}",
        mutations.len(),
        last_sync,
        token.list_id
    );

    Ok(Json(SyncResponse { mutations, timestamp }))
}

/// GET /api/ws - WebSocket endpoint for real-time sync
pub async fn websocket_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.max_message_size(crate::router::WS_MAX_MESSAGE_BYTES)
        .max_frame_size(crate::router::WS_MAX_MESSAGE_BYTES)
        .on_upgrade(|socket| handle_websocket(socket, state))
}

/// Wait for the client's first `Auth` message, verify every token, and send `AuthAck`.
///
/// Returns `Some(authorized_lists)` on success, or `None` if the auth window
/// expired, the connection was closed, or the sender could not be flushed.
async fn ws_auth_phase(
    sender: &mut SplitSink<WebSocket, Message>,
    receiver: &mut SplitStream<WebSocket>,
    state: &AppState,
) -> Option<HashSet<Uuid>> {
    // Wait up to `ws_auth_timeout` for the client to send an Auth message.
    let tokens = tokio::time::timeout(state.ws_auth_timeout, async {
        while let Some(Ok(msg)) = receiver.next().await {
            match msg {
                Message::Text(text) => {
                    if let Ok(WsMessage::Auth { tokens }) = serde_json::from_str::<WsMessage>(&text) {
                        return Some(tokens);
                    }
                    // Ignore other text frames during the auth window.
                }
                Message::Close(_) => return None,
                _ => {} // binary / ping frames — ignore during auth window
            }
        }
        None // stream ended
    })
    .await
    .ok()
    .flatten()?; // timeout or None → auth fails

    // Verify each token and collect the set of authorized list_ids.
    let mut authorized: HashSet<Uuid> = HashSet::new();
    for token_str in &tokens {
        match verify_token(state.db.pool(), token_str).await {
            Ok(Some(info)) => {
                authorized.insert(info.list_id);
            }
            Ok(None) => {
                warn!("WS auth: invalid/revoked token (ignored)");
            }
            Err(e) => {
                error!("WS auth: DB error verifying token: {e}");
            }
        }
    }

    // Acknowledge — tell the client which lists it is subscribed to.
    let ack = WsMessage::AuthAck {
        subscribed_lists: authorized.iter().cloned().collect(),
    };
    if let Ok(json) = serde_json::to_string(&ack)
        && sender.send(Message::Text(json.into())).await.is_ok()
    {
        Some(authorized)
    } else {
        None // Failed to flush AuthAck
    }
}

async fn handle_websocket(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();

    // Phase 1: authenticate within the configured timeout window.
    let authorized = if state.auth_required {
        let Some(auth) = ws_auth_phase(&mut sender, &mut receiver, &state).await else {
            warn!("WS client failed to authenticate; closing connection");
            let _ = sender.close().await;
            return;
        };
        auth
    } else {
        std::collections::HashSet::new()
    };

    let authorized = Arc::new(authorized);
    let mut mutation_rx = state.subscribe_mutations();

    // Create channel for sending messages back from recv task (e.g. Pong).
    let (response_tx, mut response_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();

    let ws_clients = state.ws_connect();
    let total_mutations = state.mutation_count.load(std::sync::atomic::Ordering::Relaxed);
    info!(
        ws_clients,
        total_mutations,
        authorized_lists = authorized.len(),
        "WebSocket client authenticated and connected"
    );

    // Spawn task to forward mutations and responses to client.
    // Only forwards mutations whose list_id is in the client's authorized set.
    let authorized_send = authorized.clone();
    let bypass_auth = !state.auth_required;
    let mut send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                result = mutation_rx.recv() => {
                    match result {
                        Ok((list_id, mutation)) => {
                            // Filter: only forward mutations for authorized lists.
                            if !bypass_auth && !authorized_send.contains(&list_id) {
                                continue;
                            }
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
                Some(msg) = response_rx.recv() => {
                    if sender.send(msg).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Handle incoming messages from client.
    // Validates that incoming mutations target an authorized list before applying.
    let recv_state = state.clone();
    let bypass_auth_recv = !state.auth_required;
    let authorized_recv = authorized.clone();
    let mut recv_task = tokio::spawn(async move {
        while let Some(Ok(msg)) = receiver.next().await {
            match msg {
                Message::Text(text) => {
                    debug!("Received WebSocket message: {}", text);

                    if let Ok(ws_msg) = serde_json::from_str::<WsMessage>(&text) {
                        match ws_msg {
                            WsMessage::Ping => {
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
                                debug!("Received unified mutation: {}", mutation.mutation_type());

                                let list_id = mutation.list_id();

                                if let Err(msg) = mutation.validate() {
                                    warn!(
                                        mutation_type = mutation.mutation_type(),
                                        error = %msg,
                                        "WS client sent invalid mutation; ignoring"
                                    );
                                    continue;
                                }

                                if !bypass_auth_recv && !authorized_recv.contains(&list_id) {
                                    warn!(
                                        list_id = %list_id,
                                        mutation_type = mutation.mutation_type(),
                                        "WS client sent mutation for unauthorized list; ignoring"
                                    );
                                    continue;
                                }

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
                                        recv_state.broadcast_to_list(list_id, mutation);
                                    }
                                    Err(e) => {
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
    headers: HeaderMap,
    Query(token_query): Query<TokenQuery>,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<CreateTokenResponse>, AuthError> {
    // Verify token (Authorization header preferred, ?token= accepted)
    let presented = raw_token(&headers, &token_query)?;
    let token_info = verify_token_string(&presented, state.db.pool()).await?;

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
    headers: HeaderMap,
    Query(token_query): Query<TokenQuery>,
) -> Result<StatusCode, AuthError> {
    // Verify token (Authorization header preferred, ?token= accepted)
    let presented = raw_token(&headers, &token_query)?;
    let token_info = verify_token_string(&presented, state.db.pool()).await?;

    // Require write permission to revoke tokens
    require_write(&token_info)?;

    // Revoke the token
    revoke_token(state.db.pool(), &presented)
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
    headers: HeaderMap,
    Query(token_query): Query<TokenQuery>,
) -> Result<Json<TokenInfoResponse>, AuthError> {
    // Verify token (Authorization header preferred, ?token= accepted)
    let presented = raw_token(&headers, &token_query)?;
    let token_info = verify_token_string(&presented, state.db.pool()).await?;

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
