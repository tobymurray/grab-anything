use serde::{Deserialize, Serialize};
use shared::Item;
use uuid::Uuid;

/// Database representation of an item with timestamps
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbItem {
    pub id: Uuid,
    pub title: String,
    pub completed: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

// Manual FromRow implementation to handle UUID as TEXT
impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for DbItem {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;

        let id_str: String = row.try_get("id")?;
        let id = Uuid::parse_str(&id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let completed_int: i64 = row.try_get("completed")?;

        Ok(DbItem {
            id,
            title: row.try_get("title")?,
            completed: completed_int != 0,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutationRecord {
    pub id: i64,
    pub mutation_type: String,
    pub item_id: Uuid,
    pub data: String,
    pub timestamp: i64,
    pub device_id: Option<String>,
}

// Manual FromRow implementation for MutationRecord
impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for MutationRecord {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;

        let item_id_str: String = row.try_get("item_id")?;
        let item_id =
            Uuid::parse_str(&item_id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        Ok(MutationRecord {
            id: row.try_get("id")?,
            mutation_type: row.try_get("mutation_type")?,
            item_id,
            data: row.try_get("data")?,
            timestamp: row.try_get("timestamp")?,
            device_id: row.try_get("device_id")?,
        })
    }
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
