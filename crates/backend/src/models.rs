use serde::{Deserialize, Serialize};
use shared::Item;
use sqlx::FromRow;
use uuid::Uuid;

/// Database representation of an item with timestamps
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct DbItem {
    pub id: Uuid,
    pub title: String,
    pub completed: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl DbItem {
    pub fn new(title: String) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            id: Uuid::new_v4(),
            title,
            completed: false,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn to_item(&self) -> Item {
        Item {
            id: self.id,
            title: self.title.clone(),
            completed: self.completed,
        }
    }

    pub fn from_item(item: Item) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            id: item.id,
            title: item.title,
            completed: item.completed,
            created_at: now,
            updated_at: now,
        }
    }
}

/// Mutation types for CRDT synchronization
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Mutation {
    Add(Item),
    UpdateTitle { id: Uuid, title: String },
    ToggleComplete(Uuid),
    Delete(Uuid),
}

/// Stored mutation record with metadata
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct MutationRecord {
    pub id: i64,
    pub mutation_type: String,
    #[sqlx(try_from = "String")]
    pub item_id: Uuid,
    pub data: String,
    pub timestamp: i64,
    pub device_id: Option<String>,
}

/// Request to sync mutations from client
#[derive(Debug, Deserialize)]
pub struct SyncRequest {
    pub mutations: Vec<Mutation>,
    pub last_sync_timestamp: Option<i64>,
    pub device_id: Option<String>,
}

/// Response with mutations from server
#[derive(Debug, Serialize)]
pub struct SyncResponse {
    pub mutations: Vec<Mutation>,
    pub timestamp: i64,
}

/// Request to create a new item
#[derive(Debug, Deserialize)]
pub struct CreateItemRequest {
    pub title: String,
}

/// Request to update an item
#[derive(Debug, Deserialize)]
pub struct UpdateItemRequest {
    pub title: Option<String>,
    pub completed: Option<bool>,
}

/// WebSocket message types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WsMessage {
    Mutation { mutation: Mutation },
    Sync { timestamp: i64 },
    Ping,
    Pong,
}
