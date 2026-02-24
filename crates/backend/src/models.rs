use serde::{Deserialize, Serialize};
use shared::{Item, Mutation};
use uuid::Uuid;

/// Database representation of a list
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbList {
    pub id: Uuid,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub position: f64,
    pub is_default: bool,
}

// Manual FromRow implementation for DbList
impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for DbList {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;

        let id_str: String = row.try_get("id")?;
        let id = Uuid::parse_str(&id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let is_default_int: i64 = row.try_get("is_default")?;

        Ok(DbList {
            id,
            name: row.try_get("name")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            position: row.try_get("position")?,
            is_default: is_default_int != 0,
        })
    }
}

/// Database representation of an item with timestamps
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbItem {
    pub id: Uuid,
    pub list_id: Uuid,
    pub title: String,
    pub completed: bool,
    pub position: f64,
    pub created_at: i64,
    pub updated_at: i64,
}

// Manual FromRow implementation to handle UUID as TEXT
impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for DbItem {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;

        let id_str: String = row.try_get("id")?;
        let id = Uuid::parse_str(&id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let list_id_str: String = row.try_get("list_id")?;
        let list_id =
            Uuid::parse_str(&list_id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let completed_int: i64 = row.try_get("completed")?;

        Ok(DbItem {
            id,
            list_id,
            title: row.try_get("title")?,
            completed: completed_int != 0,
            position: row.try_get("position")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

impl DbItem {
    pub fn new(list_id: Uuid, title: String, position: f64) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            id: Uuid::new_v4(),
            list_id,
            title,
            completed: false,
            position,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn to_item(&self) -> Item {
        Item {
            id: self.id,
            list_id: self.list_id,
            title: self.title.clone(),
            completed: self.completed,
            position: self.position,
            updated_at: self.updated_at,
        }
    }

    pub fn from_item(item: Item) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            id: item.id,
            list_id: item.list_id,
            title: item.title,
            completed: item.completed,
            position: item.position,
            created_at: now,
            updated_at: item.updated_at, // Use the timestamp from the item
        }
    }
}

impl DbList {
    /// Create a new list (used by unified mutation system)
    #[allow(dead_code)]
    pub fn new(name: String, position: f64, is_default: bool) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            id: Uuid::new_v4(),
            name,
            created_at: now,
            updated_at: now,
            position,
            is_default,
        }
    }
}

/// Stored mutation record with metadata (updated schema)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutationRecord {
    pub id: i64,
    pub mutation_type: String,
    pub target_id: Uuid,       // Changed from item_id
    pub list_id: Option<Uuid>, // New field
    pub data: String,
    pub timestamp: i64,
    pub device_id: String,    // Changed to non-optional
    pub sequence_number: i64, // New field
}

// Manual FromRow implementation for MutationRecord
impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for MutationRecord {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;

        let target_id_str: String = row.try_get("target_id")?;
        let target_id =
            Uuid::parse_str(&target_id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let list_id = match row.try_get::<Option<String>, _>("list_id")? {
            Some(id_str) => {
                Some(Uuid::parse_str(&id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?)
            }
            None => None,
        };

        Ok(MutationRecord {
            id: row.try_get("id")?,
            mutation_type: row.try_get("mutation_type")?,
            target_id,
            list_id,
            data: row.try_get("data")?,
            timestamp: row.try_get("timestamp")?,
            device_id: row.try_get("device_id")?,
            sequence_number: row.try_get("sequence_number")?,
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
    pub position: Option<f64>,
}

/// Request to create a new list
#[derive(Debug, Deserialize)]
pub struct CreateListRequest {
    pub id: Uuid,
    pub name: String,
    pub position: f64,
    pub is_default: bool,
}

/// WebSocket message types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WsMessage {
    /// Unified mutation with metadata (timestamp, device_id, sequence_number)
    UnifiedMutation {
        mutation: Mutation,
        timestamp: i64,
        device_id: String,
        sequence_number: i64,
    },
    Sync {
        timestamp: i64,
    },
    Ping,
    Pong,
}

/// Request to create a capability token
#[derive(Debug, Deserialize)]
pub struct CreateTokenRequest {
    pub permission: String, // "read" or "write"
    pub expires_at: Option<i64>,
    pub device_id: Option<String>,
}

/// Response containing a new capability token
#[derive(Debug, Serialize)]
pub struct CreateTokenResponse {
    pub token: String,
    pub list_id: Uuid,
    pub permission: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
}

/// Response containing token information (for share link preview)
#[derive(Debug, Serialize)]
pub struct TokenInfoResponse {
    pub list_id: Uuid,
    pub list_name: String,
    pub permission: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
}
