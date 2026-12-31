use axum::{
    Extension, Json,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::{
    sink::SinkExt,
    stream::{SplitSink, SplitStream, StreamExt},
};
use shared::{
    CreateListRequest, ItemField, Mutation, PROTOCOL_VERSION, ProtocolCheck, SyncRequest, SyncResponse, WsMessage,
    check_protocol,
};
use std::{collections::HashMap, sync::Arc};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::{
    capability::{
        AuthError, ExtractToken, create_token, error_response, hash_token, list_tokens_for_list, raw_token,
        require_write, revoke_token, revoke_token_by_id, token_matches, verify_token,
    },
    db::Refused,
    models::{
        CreateItemRequest, CreateTokenRequest, CreateTokenResponse, DbItem, DbList, TokenInfoResponse, TokenSummary,
        UpdateItemRequest,
    },
    rate_limit::ConnectionSlot,
    state::AppState,
};

/// Error type for handlers
#[derive(Debug)]
pub enum ApiError {
    Database(anyhow::Error),
    NotFound,
    BadRequest(String),
    Forbidden(String),
    Auth(AuthError),
    /// The list id exists (or existed) and the request's token is not one of its tokens.
    ListTaken,
    /// The client speaks a newer protocol than this server.
    ProtocolUnsupported {
        client: u32,
    },
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::Database(e) => {
                error!("Database error: {}", e);
                error_response(StatusCode::INTERNAL_SERVER_ERROR, "DATABASE_ERROR", "Database error")
            }
            ApiError::NotFound => error_response(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found"),
            ApiError::BadRequest(msg) => error_response(StatusCode::BAD_REQUEST, "BAD_REQUEST", &msg),
            ApiError::Forbidden(msg) => error_response(StatusCode::FORBIDDEN, "FORBIDDEN", &msg),
            ApiError::Auth(e) => e.into_response(),
            ApiError::ListTaken => error_response(
                StatusCode::CONFLICT,
                "LIST_TAKEN",
                "This list id is already in use with a different token",
            ),
            ApiError::ProtocolUnsupported { client } => error_response(
                StatusCode::BAD_REQUEST,
                "PROTOCOL_UNSUPPORTED",
                &format!("client protocol {client} is newer than server protocol {PROTOCOL_VERSION}"),
            ),
        }
    }
}

/// GET /api/versions: the protocol and server versions, for clients deciding whether to update.
pub async fn versions() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "protocol": PROTOCOL_VERSION,
        "server": env!("CARGO_PKG_VERSION"),
        // Set by the release build; a deploy waits until the new commit answers.
        "commit": option_env!("GIT_SHA"),
    }))
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<Refused>() {
            Ok(Refused(reason)) => ApiError::BadRequest(reason),
            Err(e) => ApiError::Database(e),
        }
    }
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        ApiError::Auth(e)
    }
}

fn auth_bypassed(state: &AppState) -> bool {
    !state.auth_required
}

pub async fn get_items(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
) -> Result<Json<Vec<DbItem>>, ApiError> {
    if auth_bypassed(&state) {
        return Ok(Json(state.db.get_all_items().await?));
    }
    let items = state.db.get_items_for_list(token.list_id).await?;
    Ok(Json(items))
}

pub async fn get_lists(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
) -> Result<Json<Vec<DbList>>, ApiError> {
    if auth_bypassed(&state) {
        return Ok(Json(state.db.get_all_lists().await?));
    }
    match state.db.get_list(token.list_id).await? {
        Some(list) => Ok(Json(vec![list])),
        None => Ok(Json(vec![])),
    }
}

/// Repeating a request with the same token succeeds, so a client that lost the response can retry.
pub async fn create_list(
    State(state): State<AppState>,
    Json(req): Json<CreateListRequest>,
) -> Result<Json<DbList>, ApiError> {
    shared::validate_text("list name", &req.name).map_err(ApiError::BadRequest)?;
    shared::validate_position("list position", &req.position).map_err(ApiError::BadRequest)?;
    shared::validate_new_token(&req.token).map_err(ApiError::BadRequest)?;
    validate_device_id(req.device_id.as_deref())?;

    let now = chrono::Utc::now().timestamp_millis();
    let list = DbList {
        id: req.list_id,
        name: req.name,
        created_at: now,
        updated_at: now,
        position: req.position,
        is_default: req.is_default,
    };

    let registered = state
        .db
        .register_list(&list.to_list(), &hash_token(&req.token), now, req.device_id.as_deref())
        .await?;
    if let Some(seq) = registered {
        state.broadcast_to_list(list.id, seq, "api", Mutation::ListAdd(list.to_list()));
        tracing::info!(list_id = %list.id, "Created list");
        return Ok(Json(list));
    }

    // Without token checks every device gets every list, and may change it.
    if auth_bypassed(&state)
        && let Some(existing) = state.db.get_list(req.list_id).await?
    {
        return Ok(Json(existing));
    }

    match verify_token(state.db.pool(), &req.token).await {
        Ok(info) if info.list_id == req.list_id => {
            let existing = state.db.get_list(req.list_id).await?.ok_or(ApiError::NotFound)?;
            Ok(Json(existing))
        }
        Err(e @ (AuthError::ListDeleted | AuthError::RevokedToken | AuthError::InternalError)) => Err(e.into()),
        _ => Err(ApiError::ListTaken),
    }
}

/// POST /api/items - Create a new item in the token's list (requires write permission)
pub async fn create_item(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Json(req): Json<CreateItemRequest>,
) -> Result<Json<DbItem>, ApiError> {
    require_write(&token).map_err(ApiError::from)?;
    shared::validate_text("item title", &req.title).map_err(ApiError::BadRequest)?;
    shared::validate_notes(&req.notes).map_err(ApiError::BadRequest)?;
    if auth_bypassed(&state) {
        return Err(ApiError::BadRequest(
            "POST /api/items needs a list-scoped token; use /api/sync with an ItemAdd mutation".to_string(),
        ));
    }

    let items = state.db.get_items_for_list(token.list_id).await?;
    let last_position = items.iter().map(|i| i.position.as_str()).max();
    let position = shared::fractional::key_between(last_position, None).map_err(anyhow::Error::from)?;

    let now = chrono::Utc::now().timestamp_millis();
    let item = DbItem {
        id: Uuid::new_v4(),
        list_id: token.list_id,
        title: req.title,
        completed: false,
        position,
        notes: req.notes,
        created_at: now,
        updated_at: now,
        field_times: shared::FieldTimes::all(now),
    };
    state.db.create_item(&item).await?;

    let mutation = Mutation::ItemAdd(item.to_item());
    let seq = state.db.log_unified_mutation(&mutation, now, "api", 0).await?;
    state.broadcast_to_list(token.list_id, seq, "api", mutation);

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
    let requested: Vec<ItemField> = [
        req.title.map(ItemField::Title),
        req.completed.map(ItemField::Completed),
        req.position.map(ItemField::Position),
        req.notes.map(ItemField::Notes),
    ]
    .into_iter()
    .flatten()
    .collect();
    requested
        .iter()
        .try_for_each(ItemField::validate)
        .map_err(ApiError::BadRequest)?;

    let item = state.db.get_item(id).await?.ok_or(ApiError::NotFound)?;

    if state.auth_required && item.list_id != token.list_id {
        return Err(ApiError::Forbidden(
            "This token does not grant access to this item".to_string(),
        ));
    }

    let list_id = item.list_id;
    let updated_at = shared::next_updated_at(item.updated_at);
    let current = item.to_item().into_fields();
    let changed = requested
        .into_iter()
        .filter(|field| !current.iter().any(|(value, _)| value == field));

    let now = chrono::Utc::now().timestamp_millis();
    for (idx, field) in changed.enumerate() {
        let mutation = Mutation::ItemSet {
            id,
            list_id,
            field,
            updated_at,
        };
        if let Some(seq) = state.db.apply_mutation(&mutation, now, "api", idx as i64).await? {
            state.broadcast_to_list(list_id, seq, "api", mutation);
        }
    }

    let item = state.db.get_item(id).await?.ok_or(ApiError::NotFound)?;
    Ok(Json(item))
}

/// DELETE /api/items/:id - Delete an item (requires write permission; token must own the item's list)
pub async fn delete_item(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    require_write(&token).map_err(ApiError::from)?;

    let item = state.db.get_item(id).await?.ok_or(ApiError::NotFound)?;
    let list_id = item.list_id;

    if state.auth_required && list_id != token.list_id {
        return Err(ApiError::Forbidden(
            "This token does not grant access to this item".to_string(),
        ));
    }

    let mutation = Mutation::ItemDelete { id, list_id };
    let timestamp = chrono::Utc::now().timestamp_millis();
    if let Some(seq) = state.db.apply_mutation(&mutation, timestamp, "api", 0).await? {
        state.broadcast_to_list(list_id, seq, "api", mutation);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/sync: apply the client's mutations, then return either the list's
/// mutations after `since` or, when `since` is missing or older than the retained
/// history, a snapshot of the list. A read token may pull; a request carrying any
/// mutation needs a write token and is otherwise rejected before anything is applied.
pub async fn sync_mutations(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Json(req): Json<SyncRequest>,
) -> Result<Json<SyncResponse>, ApiError> {
    if !req.mutations.is_empty() {
        require_write(&token)?;
    }
    if check_protocol(req.protocol, PROTOCOL_VERSION) == ProtocolCheck::ServerOutdated {
        return Err(ApiError::ProtocolUnsupported { client: req.protocol });
    }

    tracing::info!(
        "📥 Sync request with {} mutations for list {} (since {:?})",
        req.mutations.len(),
        token.list_id,
        req.since
    );

    validate_device_id(req.device_id.as_deref())?;
    let device_id = req.device_id.as_deref().unwrap_or("unknown");
    // The client may still hold these items with a cursor already past their logged deletion.
    let mut already_deleted = Vec::new();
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
        match state
            .db
            .apply_mutation(mutation, timestamp, device_id, idx as i64)
            .await
        {
            Ok(None) => already_deleted.push(Mutation::ItemDelete {
                id: mutation.target_id(),
                list_id,
            }),
            Ok(Some(seq)) => {
                tracing::debug!(
                    mutation_type = mutation.mutation_type(),
                    target_id = %mutation.target_id(),
                    seq,
                    source = "http_sync",
                    "Applied mutation"
                );
                state.broadcast_to_list(list_id, seq, device_id, mutation.clone());
            }
            Err(e) => {
                tracing::error!(
                    mutation_type = mutation.mutation_type(),
                    target_id = %mutation.target_id(),
                    error = %e,
                    source = "http_sync",
                    "Failed to apply mutation"
                );
                return Err(e.into());
            }
        }
    }

    if auth_bypassed(&state) {
        let since = req.since.unwrap_or(0);
        let rows = state.db.mutations_after_any_list(since).await?;
        let cursor = rows.last().map(|(_, id)| *id).unwrap_or(since);
        let mut mutations: Vec<Mutation> = Vec::new();
        let mut log: Vec<Mutation> = rows.into_iter().map(|(m, _)| m).collect();
        if req.since.is_none() {
            // The log alone cannot rebuild a list, because old rows are dropped from it.
            let lists = state.db.get_all_lists().await?;
            let items = state.db.get_all_items().await?;
            mutations.extend(lists.iter().map(|l| Mutation::ListAdd(l.to_list())));
            mutations.extend(items.iter().map(|i| Mutation::ItemAdd(i.to_item())));
            // The rest of the log stays: an add does nothing to a list or item the device still holds.
            log.retain(|m| !matches!(m, Mutation::ListAdd(_) | Mutation::ItemAdd(_)));
        }
        mutations.extend(log);
        mutations.extend(already_deleted);
        return Ok(Json(SyncResponse {
            mutations,
            cursor,
            snapshot: None,
            reset: false,
            protocol: PROTOCOL_VERSION,
        }));
    }

    let floor = state.db.compaction_floor(token.list_id).await?;
    let head = state.db.list_cursor(token.list_id).await?;
    // Only a database that went back in time leaves a cursor past the head.
    let resumable = req.since.filter(|since| (floor..=head).contains(since));
    let response = match resumable {
        Some(since) => {
            let rows = state.db.mutations_after(token.list_id, since).await?;
            let cursor = rows.last().map(|(_, seq)| *seq).unwrap_or(since);
            SyncResponse {
                mutations: rows.into_iter().map(|(m, _)| m).chain(already_deleted).collect(),
                cursor,
                snapshot: None,
                reset: false,
                protocol: PROTOCOL_VERSION,
            }
        }
        None => {
            let (snapshot, cursor) = state.db.snapshot(token.list_id).await?.ok_or(ApiError::NotFound)?;
            SyncResponse {
                mutations: already_deleted,
                cursor,
                snapshot: Some(snapshot),
                reset: req.since.is_some(),
                protocol: PROTOCOL_VERSION,
            }
        }
    };

    tracing::info!(
        "📤 Sync response for list {}: {} mutations, snapshot: {}, reset: {}, cursor {}",
        token.list_id,
        response.mutations.len(),
        response.snapshot.is_some(),
        response.reset,
        response.cursor
    );

    Ok(Json(response))
}

pub async fn websocket_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    slot: Option<Extension<Arc<ConnectionSlot>>>,
) -> Response {
    ws.max_message_size(crate::router::WS_MAX_MESSAGE_BYTES)
        .max_frame_size(crate::router::WS_MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            // Dropping it frees the slot, so it has to live as long as the connection.
            let _slot = slot;
            handle_websocket(socket, state).await;
        })
}

/// The verified tokens a WebSocket client presented, by list. A token is verified again
/// each time it is used, so one that is revoked or expires stops working on open sockets.
struct SocketGrants(HashMap<Uuid, Vec<String>>);

impl SocketGrants {
    fn covers(&self, list_id: Uuid) -> bool {
        self.0.contains_key(&list_id)
    }

    /// A deleted list stays readable: its holders still have to receive the deletion.
    async fn can_read(&self, state: &AppState, list_id: Uuid) -> bool {
        for token in self.0.get(&list_id).into_iter().flatten() {
            if matches!(
                verify_token(state.db.pool(), token).await,
                Ok(_) | Err(AuthError::ListDeleted)
            ) {
                return true;
            }
        }
        false
    }

    async fn can_write(&self, state: &AppState, list_id: Uuid) -> bool {
        for token in self.0.get(&list_id).into_iter().flatten() {
            if verify_token(state.db.pool(), token)
                .await
                .is_ok_and(|info| info.permission.can_write())
            {
                return true;
            }
        }
        false
    }
}

/// Returns `Some(grants)` on success, or `None` if the auth window
/// expired, the connection was closed, the tokens could not be checked, or the sender could not be flushed.
async fn ws_auth_phase(
    sender: &mut SplitSink<WebSocket, Message>,
    receiver: &mut SplitStream<WebSocket>,
    state: &AppState,
) -> Option<SocketGrants> {
    // Wait up to `ws_auth_timeout` for the client to send an Auth message.
    let tokens = tokio::time::timeout(state.ws_auth_timeout, async {
        while let Some(Ok(msg)) = receiver.next().await {
            match msg {
                Message::Text(text) => {
                    if let Ok(WsMessage::Auth { tokens, protocol }) = serde_json::from_str::<WsMessage>(&text) {
                        if check_protocol(protocol, PROTOCOL_VERSION) != ProtocolCheck::Compatible {
                            warn!(
                                client_protocol = protocol,
                                server_protocol = PROTOCOL_VERSION,
                                "WS client protocol differs"
                            );
                        }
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

    // Verify each token and group the valid ones by list.
    let mut grants: HashMap<Uuid, Vec<String>> = HashMap::new();
    for token_str in tokens {
        match verify_token(state.db.pool(), &token_str).await {
            Ok(info) => {
                grants.entry(info.list_id).or_default().push(token_str);
            }
            Err(AuthError::InternalError) => {
                // Leaving the token out would tell the client that it is not good.
                error!("WS auth: DB error verifying token");
                return None;
            }
            Err(e) => {
                warn!(errcode = e.errcode(), "WS auth: token not accepted (ignored)");
            }
        }
    }

    // Acknowledge — tell the client which lists it is subscribed to.
    let ack = WsMessage::AuthAck {
        subscribed_lists: grants.keys().copied().collect(),
        protocol: PROTOCOL_VERSION,
    };
    if let Ok(json) = serde_json::to_string(&ack)
        && sender.send(Message::Text(json.into())).await.is_ok()
    {
        Some(SocketGrants(grants))
    } else {
        None // Failed to flush AuthAck
    }
}

async fn handle_websocket(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();

    // Phase 1: authenticate within the configured timeout window.
    // `None` means token checks are bypassed.
    let grants = if state.auth_required {
        let Some(auth) = ws_auth_phase(&mut sender, &mut receiver, &state).await else {
            warn!("WS client failed to authenticate; closing connection");
            let _ = sender.close().await;
            return;
        };
        Some(auth)
    } else {
        None
    };

    let grants = Arc::new(grants);
    let mut mutation_rx = state.subscribe_mutations();

    // Create channel for sending messages back from recv task (e.g. Pong).
    let (response_tx, mut response_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();

    let ws_clients = state.ws_connect();
    let total_mutations = state.mutation_count.load(std::sync::atomic::Ordering::Relaxed);
    info!(
        ws_clients,
        total_mutations,
        authorized_lists = grants.as_ref().as_ref().map_or(0, |g| g.0.len()),
        "WebSocket client authenticated and connected"
    );

    // Spawn task to forward mutations and responses to client.
    // Only forwards mutations for lists the client's tokens still grant access to.
    let send_grants = grants.clone();
    let send_state = state.clone();
    let idle_timeout = state.ws_idle_timeout;
    let mut send_task = tokio::spawn(async move {
        // Browsers answer pings by themselves, so only a connection whose peer is gone goes idle.
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + idle_timeout / 3, idle_timeout / 3);
        loop {
            tokio::select! {
                _ = ping.tick() => {
                    if sender.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
                result = mutation_rx.recv() => {
                    match result {
                        Ok(applied) => {
                            if let Some(grants) = send_grants.as_ref() {
                                if !grants.covers(applied.list_id) {
                                    continue;
                                }
                                if !grants.can_read(&send_state, applied.list_id).await {
                                    info!(
                                        list_id = %applied.list_id,
                                        "WS token no longer valid; closing so the client re-authenticates"
                                    );
                                    let _ = sender.close().await;
                                    break;
                                }
                            }
                            let msg = WsMessage::Mutated {
                                mutation: applied.mutation,
                                seq: applied.seq,
                                device_id: applied.device_id,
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
    // Applies a mutation only if the client holds a valid write token for its list.
    let recv_state = state.clone();
    let recv_grants = grants.clone();
    let mut recv_task = tokio::spawn(async move {
        while let Ok(Some(Ok(msg))) = tokio::time::timeout(idle_timeout, receiver.next()).await {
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
                            WsMessage::Mutate { mutation, device_id } => {
                                debug!("Received mutation: {}", mutation.mutation_type());

                                let list_id = mutation.list_id();

                                if let Err(msg) = mutation
                                    .validate()
                                    .and_then(|()| shared::validate_device_id(&device_id))
                                {
                                    warn!(
                                        mutation_type = mutation.mutation_type(),
                                        error = %msg,
                                        "WS client sent invalid mutation; ignoring"
                                    );
                                    continue;
                                }

                                if let Some(grants) = recv_grants.as_ref()
                                    && !grants.can_write(&recv_state, list_id).await
                                {
                                    warn!(
                                        list_id = %list_id,
                                        mutation_type = mutation.mutation_type(),
                                        "WS client sent mutation without write access to its list; ignoring"
                                    );
                                    continue;
                                }

                                match process_unified_mutation(&recv_state, &mutation, &device_id).await {
                                    // Only `/api/sync` tells the client.
                                    Ok(None) => {}
                                    Ok(Some(seq)) => {
                                        recv_state.broadcast_to_list(list_id, seq, &device_id, mutation);
                                    }
                                    Err(e) => {
                                        warn!("Rejected mutation: {}", e);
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

/// Applies a WebSocket client's mutation; returns the per-list sequence number it received, or `None` if refused.
async fn process_unified_mutation(
    state: &AppState,
    mutation: &Mutation,
    device_id: &str,
) -> anyhow::Result<Option<i64>> {
    let timestamp = chrono::Utc::now().timestamp_millis();
    let Some(seq) = state.db.apply_mutation(mutation, timestamp, device_id, 0).await? else {
        return Ok(None);
    };
    tracing::info!(
        mutation_type = mutation.mutation_type(),
        target_id = %mutation.target_id(),
        seq,
        device_id,
        source = "websocket",
        "Applied mutation"
    );
    Ok(Some(seq))
}

// ============================================================================
// Capability Token Management Handlers
// ============================================================================

/// POST /api/lists/{list_id}/tokens/authorized - Create token with authentication
///
/// Requires an existing write token for the list.
pub async fn create_list_token_authenticated(
    State(state): State<AppState>,
    Path(list_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<CreateTokenResponse>, ApiError> {
    let presented = raw_token(&headers)?;
    let token_info = verify_token(state.db.pool(), &presented).await?;

    if token_info.list_id != list_id {
        return Err(ApiError::Auth(AuthError::InsufficientPermission));
    }

    require_write(&token_info)?;

    let permission = req
        .permission
        .parse::<shared::Permission>()
        .map_err(|_| ApiError::BadRequest("Invalid permission".to_string()))?;
    validate_expiry(req.expires_at)?;
    validate_device_id(req.device_id.as_deref())?;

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
    .await?;

    Ok(Json(CreateTokenResponse {
        token: token.token,
        list_id,
        permission: permission.as_str().to_string(),
        created_at: shared::current_timestamp_ms(),
        expires_at: req.expires_at,
    }))
}

fn validate_device_id(device_id: Option<&str>) -> Result<(), ApiError> {
    shared::validate_device_id(device_id.unwrap_or_default()).map_err(ApiError::BadRequest)
}

/// A token expiry must be absent or in the future.
fn validate_expiry(expires_at: Option<i64>) -> Result<(), ApiError> {
    match expires_at {
        Some(at) if at <= chrono::Utc::now().timestamp_millis() => {
            Err(ApiError::BadRequest("expires_at must be in the future".to_string()))
        }
        _ => Ok(()),
    }
}

/// GET /api/lists/{list_id}/tokens: every token minted for the list, metadata only; needs a write token for it.
pub async fn list_list_tokens(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Path(list_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Vec<TokenSummary>>, ApiError> {
    require_write(&token).map_err(ApiError::from)?;
    if state.auth_required && token.list_id != list_id {
        return Err(ApiError::Auth(AuthError::InsufficientPermission));
    }
    let presented = raw_token(&headers).unwrap_or_default();
    let records = list_tokens_for_list(state.db.pool(), list_id).await?;
    let summaries = records
        .iter()
        .map(|r| TokenSummary {
            id: r.id,
            permission: r.permission.as_str().to_string(),
            created_at: r.created_at,
            expires_at: r.expires_at,
            revoked_at: r.revoked_at,
            created_by_device_id: r.created_by_device_id.clone(),
            is_current: token_matches(r, &presented),
        })
        .collect();
    Ok(Json(summaries))
}

/// DELETE /api/lists/{list_id}/tokens/{token_id}: revoke one of the list's tokens; needs a write token for it.
pub async fn revoke_list_token_by_id(
    ExtractToken(token): ExtractToken,
    State(state): State<AppState>,
    Path((list_id, token_id)): Path<(Uuid, i64)>,
) -> Result<StatusCode, ApiError> {
    require_write(&token).map_err(ApiError::from)?;
    if state.auth_required && token.list_id != list_id {
        return Err(ApiError::Auth(AuthError::InsufficientPermission));
    }
    let existed = list_tokens_for_list(state.db.pool(), list_id)
        .await?
        .iter()
        .any(|r| r.id == token_id);
    if !existed {
        return Err(ApiError::NotFound);
    }
    let revoked = revoke_token_by_id(state.db.pool(), list_id, token_id).await?;
    tracing::info!(list_id = %list_id, token_id, newly_revoked = revoked, "Token revoked by id");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn revoke_list_token(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode, AuthError> {
    let presented = raw_token(&headers)?;
    let token_info = verify_token(state.db.pool(), &presented).await?;

    require_write(&token_info)?;

    revoke_token(state.db.pool(), &presented)
        .await
        .map_err(|_| AuthError::InternalError)?;

    tracing::info!(list_id = %token_info.list_id, "Token revoked");

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/tokens/info - Get information about a capability token
///
/// Used for share link previews - shows which list the token grants access to.
/// The token itself is passed as the bearer header.
pub async fn get_token_info(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<TokenInfoResponse>, AuthError> {
    let presented = raw_token(&headers)?;
    let token_info = verify_token(state.db.pool(), &presented).await?;

    let list = state
        .db
        .get_list(token_info.list_id)
        .await
        .map_err(|_| AuthError::InternalError)?
        .ok_or(AuthError::ListDeleted)?;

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
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["errcode"], "BAD_REQUEST");
        assert_eq!(json["error"], "invalid input");
    }

    /// A distinct message must produce a distinct body — this catches any
    /// accidental static-string substitution that would hide per-call messages.
    #[tokio::test]
    async fn test_api_error_bad_request_preserves_message() {
        let msg = "list_id must be a valid UUID".to_string();
        let response = ApiError::BadRequest(msg.clone()).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"], msg);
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
