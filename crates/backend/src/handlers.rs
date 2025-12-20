use axum::{
    Json,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures::{sink::SinkExt, stream::StreamExt};
use shared::Mutation;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::{
    models::{
        CreateItemRequest, CreateListRequest, DbItem, DbList, SyncRequest, SyncResponse,
        UpdateItemRequest, WsMessage,
    },
    state::AppState,
};

/// Error type for handlers
#[derive(Debug)]
pub enum ApiError {
    Database(anyhow::Error),
    NotFound,
    BadRequest(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::Database(e) => {
                error!("Database error: {}", e);
                (StatusCode::INTERNAL_SERVER_ERROR, "Database error")
            }
            ApiError::NotFound => (StatusCode::NOT_FOUND, "Not found"),
            ApiError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg.leak() as &str),
        };

        (status, message).into_response()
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

    let item = DbItem::new(default_list.id, req.title, max_position + 1.0);
    state.db.create_item(&item).await?;

    // Log mutation and broadcast using unified mutation system
    let mutation = Mutation::ItemAdd(item.to_item());
    let timestamp = chrono::Utc::now().timestamp_millis();
    state
        .db
        .log_unified_mutation(&mutation, timestamp, "api", 0)
        .await?;
    state.broadcast_mutation(mutation);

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
        mutations.push(Mutation::ItemUpdateTitle { id, title });
    }

    if let Some(completed) = req.completed
        && item.completed != completed
    {
        item.completed = completed;
        item.updated_at = now;
        mutations.push(Mutation::ItemSetComplete { id, completed });
    }

    if let Some(position) = req.position
        && (item.position - position).abs() > 0.0001
    {
        item.position = position;
        item.updated_at = now;
        mutations.push(Mutation::ItemUpdatePosition { id, position });
    }

    state.db.update_item(&item).await?;

    // Log and broadcast mutations using unified mutation system
    for (idx, mutation) in mutations.iter().enumerate() {
        state
            .db
            .log_unified_mutation(mutation, now, "api", idx as i64)
            .await?;
        state.broadcast_mutation(mutation.clone());
    }

    Ok(Json(item))
}

/// DELETE /api/items/:id - Delete an item
pub async fn delete_item(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.db.delete_item(id).await?;

    // Log mutation and broadcast using unified mutation system
    let mutation = Mutation::ItemDelete(id);
    let timestamp = chrono::Utc::now().timestamp_millis();
    state
        .db
        .log_unified_mutation(&mutation, timestamp, "api", 0)
        .await?;
    state.broadcast_mutation(mutation);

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
                // Broadcast to WebSocket clients
                state.broadcast_mutation(mutation.clone());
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

    Ok(Json(SyncResponse {
        mutations,
        timestamp,
    }))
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

    info!("WebSocket client connected");

    // Spawn task to forward mutations and responses to client
    let mut send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                // Forward unified mutations to client
                Ok(mutation) = mutation_rx.recv() => {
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
                                        // Broadcast to other clients
                                        recv_state.broadcast_mutation(mutation);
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

    info!("WebSocket client disconnected");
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
