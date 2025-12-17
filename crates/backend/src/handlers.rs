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
use shared::ItemMutation;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::{
    models::{
        CreateItemRequest, DbItem, DbList, SyncRequest, SyncResponse, UpdateItemRequest, WsMessage,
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

/// POST /api/items - Create a new item
pub async fn create_item(
    State(state): State<AppState>,
    Json(req): Json<CreateItemRequest>,
) -> Result<Json<DbItem>, ApiError> {
    // Get the default list
    let default_list = state.db.get_default_list().await?;

    // Get the highest position for items in the default list
    let items = state.db.get_items_for_list(default_list.id).await?;
    let max_position = items.iter().map(|i| i.position).fold(0.0, f64::max);

    let item = DbItem::new(default_list.id, req.title, max_position + 1.0);
    state.db.create_item(&item).await?;

    // Log mutation and broadcast
    let mutation = ItemMutation::Add(item.to_item());
    state.db.log_mutation(&mutation, None).await?;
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
        mutations.push(ItemMutation::UpdateTitle {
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
        mutations.push(ItemMutation::SetComplete {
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
        mutations.push(ItemMutation::UpdatePosition {
            id,
            position,
            updated_at: now,
        });
    }

    state.db.update_item(&item).await?;

    // Log and broadcast mutations
    for mutation in mutations {
        state.db.log_mutation(&mutation, None).await?;
        state.broadcast_mutation(mutation);
    }

    Ok(Json(item))
}

/// DELETE /api/items/:id - Delete an item
pub async fn delete_item(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.db.delete_item(id).await?;

    // Log mutation and broadcast
    let mutation = ItemMutation::Delete(id);
    state.db.log_mutation(&mutation, None).await?;
    state.broadcast_mutation(mutation);

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/sync - Sync mutations with server
pub async fn sync_mutations(
    State(state): State<AppState>,
    Json(req): Json<SyncRequest>,
) -> Result<Json<SyncResponse>, ApiError> {
    // Apply client mutations to server with Last-Write-Wins conflict resolution
    for mutation in &req.mutations {
        let applied = match mutation {
            ItemMutation::Add(item) => {
                let db_item = DbItem::from_item(item.clone());
                // Check if item already exists to avoid conflicts
                if state.db.get_item(item.id).await?.is_none() {
                    state.db.create_item(&db_item).await?;
                    tracing::info!(
                        item_id = %item.id,
                        title = %item.title,
                        updated_at = item.updated_at,
                        "✅ Applied Add mutation"
                    );
                    true
                } else {
                    tracing::debug!(
                        item_id = %item.id,
                        "⏭️  Skipped Add mutation - item already exists"
                    );
                    false
                }
            }
            ItemMutation::UpdateTitle {
                id,
                title,
                updated_at,
            } => {
                if let Some(mut item) = state.db.get_item(*id).await? {
                    // Last-Write-Wins: only apply if mutation is newer
                    if *updated_at > item.updated_at {
                        let old_title = item.title.clone();
                        item.title = title.clone();
                        item.updated_at = *updated_at;
                        state.db.update_item(&item).await?;
                        tracing::info!(
                            item_id = %id,
                            old_title = %old_title,
                            new_title = %title,
                            mutation_ts = updated_at,
                            item_ts = item.updated_at,
                            "✅ Applied UpdateTitle mutation (LWW)"
                        );
                        true
                    } else {
                        tracing::warn!(
                            item_id = %id,
                            mutation_ts = updated_at,
                            item_ts = item.updated_at,
                            "⏭️  Rejected UpdateTitle mutation - older than current state (LWW)"
                        );
                        false
                    }
                } else {
                    tracing::warn!(
                        item_id = %id,
                        "⚠️  UpdateTitle mutation for non-existent item"
                    );
                    false
                }
            }
            ItemMutation::SetComplete {
                id,
                completed,
                updated_at,
            } => {
                if let Some(mut item) = state.db.get_item(*id).await? {
                    // Last-Write-Wins: only apply if mutation is newer
                    if *updated_at > item.updated_at {
                        item.completed = *completed;
                        item.updated_at = *updated_at;
                        state.db.update_item(&item).await?;
                        tracing::info!(
                            item_id = %id,
                            completed = completed,
                            mutation_ts = updated_at,
                            item_ts = item.updated_at,
                            "✅ Applied SetComplete mutation (LWW)"
                        );
                        true
                    } else {
                        tracing::warn!(
                            item_id = %id,
                            mutation_ts = updated_at,
                            item_ts = item.updated_at,
                            "⏭️  Rejected SetComplete mutation - older than current state (LWW)"
                        );
                        false
                    }
                } else {
                    tracing::warn!(
                        item_id = %id,
                        "⚠️  SetComplete mutation for non-existent item"
                    );
                    false
                }
            }
            ItemMutation::UpdatePosition {
                id,
                position,
                updated_at,
            } => {
                if let Some(mut item) = state.db.get_item(*id).await? {
                    // Last-Write-Wins: only apply if mutation is newer
                    if *updated_at > item.updated_at {
                        let old_position = item.position;
                        item.position = *position;
                        item.updated_at = *updated_at;
                        state.db.update_item(&item).await?;
                        tracing::info!(
                            item_id = %id,
                            old_position = old_position,
                            new_position = position,
                            mutation_ts = updated_at,
                            item_ts = item.updated_at,
                            "✅ Applied UpdatePosition mutation (LWW)"
                        );
                        true
                    } else {
                        tracing::warn!(
                            item_id = %id,
                            mutation_ts = updated_at,
                            item_ts = item.updated_at,
                            "⏭️  Rejected UpdatePosition mutation - older than current state (LWW)"
                        );
                        false
                    }
                } else {
                    tracing::warn!(
                        item_id = %id,
                        "⚠️  UpdatePosition mutation for non-existent item"
                    );
                    false
                }
            }
            ItemMutation::Delete(id) => {
                if state.db.get_item(*id).await?.is_some() {
                    state.db.delete_item(*id).await?;
                    tracing::info!(
                        item_id = %id,
                        "✅ Applied Delete mutation"
                    );
                    true
                } else {
                    tracing::debug!(
                        item_id = %id,
                        "⏭️  Skipped Delete mutation - item doesn't exist"
                    );
                    false
                }
            }
        };

        // Only log and broadcast mutations that were actually applied
        if applied {
            state
                .db
                .log_mutation(mutation, req.device_id.clone())
                .await?;
            state.broadcast_mutation(mutation.clone());
        }
    }

    // Get mutations from server since client's last sync
    let last_sync = req.last_sync_timestamp.unwrap_or(0);
    let mutation_records = state.db.get_mutations_since(last_sync).await?;

    let mutations: Vec<ItemMutation> = mutation_records
        .iter()
        .filter_map(|record| serde_json::from_str(&record.data).ok())
        .collect();

    let timestamp = chrono::Utc::now().timestamp_millis();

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
                // Forward broadcast mutations to client
                Ok(mutation) = mutation_rx.recv() => {
                    let msg = WsMessage::Mutation { mutation };
                    if let Ok(json) = serde_json::to_string(&msg) &&  sender.send(Message::Text(json.into())).await.is_err() {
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
                            WsMessage::Mutation { mutation } => {
                                debug!("Received WebSocket message: {:?}", text);

                                // Process client mutation
                                match process_client_mutation(&recv_state, &mutation).await {
                                    Ok(_) => {
                                        // Only broadcast if mutation was successfully applied
                                        recv_state.broadcast_mutation(mutation);
                                    }
                                    Err(e) => {
                                        // Don't broadcast mutations that failed to apply
                                        warn!("Rejected client mutation: {}", e);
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

/// Process a mutation received from a WebSocket client
async fn process_client_mutation(state: &AppState, mutation: &ItemMutation) -> anyhow::Result<()> {
    let applied = match mutation {
        ItemMutation::Add(item) => {
            let db_item = DbItem::from_item(item.clone());
            // Check if item already exists to avoid conflicts
            if state.db.get_item(item.id).await?.is_none() {
                state.db.create_item(&db_item).await?;
                tracing::info!(
                    item_id = %item.id,
                    title = %item.title,
                    updated_at = item.updated_at,
                    source = "websocket",
                    "✅ Applied Add mutation"
                );
                true
            } else {
                tracing::debug!(
                    item_id = %item.id,
                    source = "websocket",
                    "⏭️  Skipped Add mutation - item already exists"
                );
                false
            }
        }
        ItemMutation::UpdateTitle {
            id,
            title,
            updated_at,
        } => {
            if let Some(mut item) = state.db.get_item(*id).await? {
                // Last-Write-Wins: only apply if mutation is newer
                if *updated_at > item.updated_at {
                    let old_title = item.title.clone();
                    item.title = title.clone();
                    item.updated_at = *updated_at;
                    state.db.update_item(&item).await?;
                    tracing::info!(
                        item_id = %id,
                        old_title = %old_title,
                        new_title = %title,
                        mutation_ts = updated_at,
                        item_ts = item.updated_at,
                        source = "websocket",
                        "✅ Applied UpdateTitle mutation (LWW)"
                    );
                    true
                } else {
                    tracing::warn!(
                        item_id = %id,
                        mutation_ts = updated_at,
                        item_ts = item.updated_at,
                        source = "websocket",
                        "⏭️  Rejected UpdateTitle mutation - older than current state (LWW)"
                    );
                    false
                }
            } else {
                tracing::warn!(
                    item_id = %id,
                    source = "websocket",
                    "⚠️  UpdateTitle mutation for non-existent item"
                );
                false
            }
        }
        ItemMutation::SetComplete {
            id,
            completed,
            updated_at,
        } => {
            if let Some(mut item) = state.db.get_item(*id).await? {
                // Last-Write-Wins: only apply if mutation is newer
                if *updated_at > item.updated_at {
                    item.completed = *completed;
                    item.updated_at = *updated_at;
                    state.db.update_item(&item).await?;
                    tracing::info!(
                        item_id = %id,
                        completed = completed,
                        mutation_ts = updated_at,
                        item_ts = item.updated_at,
                        source = "websocket",
                        "✅ Applied SetComplete mutation (LWW)"
                    );
                    true
                } else {
                    tracing::warn!(
                        item_id = %id,
                        mutation_ts = updated_at,
                        item_ts = item.updated_at,
                        source = "websocket",
                        "⏭️  Rejected SetComplete mutation - older than current state (LWW)"
                    );
                    false
                }
            } else {
                tracing::warn!(
                    item_id = %id,
                    source = "websocket",
                    "⚠️  SetComplete mutation for non-existent item"
                );
                false
            }
        }
        ItemMutation::UpdatePosition {
            id,
            position,
            updated_at,
        } => {
            if let Some(mut item) = state.db.get_item(*id).await? {
                // Last-Write-Wins: only apply if mutation is newer
                if *updated_at > item.updated_at {
                    let old_position = item.position;
                    item.position = *position;
                    item.updated_at = *updated_at;
                    state.db.update_item(&item).await?;
                    tracing::info!(
                        item_id = %id,
                        old_position = old_position,
                        new_position = position,
                        mutation_ts = updated_at,
                        item_ts = item.updated_at,
                        source = "websocket",
                        "✅ Applied UpdatePosition mutation (LWW)"
                    );
                    true
                } else {
                    tracing::warn!(
                        item_id = %id,
                        mutation_ts = updated_at,
                        item_ts = item.updated_at,
                        source = "websocket",
                        "⏭️  Rejected UpdatePosition mutation - older than current state (LWW)"
                    );
                    false
                }
            } else {
                tracing::warn!(
                    item_id = %id,
                    source = "websocket",
                    "⚠️  UpdatePosition mutation for non-existent item"
                );
                false
            }
        }
        ItemMutation::Delete(id) => {
            if state.db.get_item(*id).await?.is_some() {
                state.db.delete_item(*id).await?;
                tracing::info!(
                    item_id = %id,
                    source = "websocket",
                    "✅ Applied Delete mutation"
                );
                true
            } else {
                tracing::debug!(
                    item_id = %id,
                    source = "websocket",
                    "⏭️  Skipped Delete mutation - item doesn't exist"
                );
                false
            }
        }
    };

    // Only log and broadcast if the mutation was actually applied
    if applied {
        state.db.log_mutation(mutation, None).await?;
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "Mutation was rejected or item does not exist"
        ))
    }
}
