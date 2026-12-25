use serde::{Deserialize, Serialize};
use shared::{FieldTimes, Item, List};
use uuid::Uuid;

/// Database representation of a list
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbList {
    pub id: Uuid,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub position: String,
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

impl DbList {
    pub fn to_list(&self) -> List {
        List {
            id: self.id,
            name: self.name.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            position: self.position.clone(),
            is_default: self.is_default,
        }
    }
}

/// Database representation of an item with timestamps
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbItem {
    pub id: Uuid,
    pub list_id: Uuid,
    pub title: String,
    pub completed: bool,
    pub position: String,
    pub notes: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub field_times: FieldTimes,
}

// Manual FromRow implementation to handle UUID as TEXT
impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for DbItem {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;

        let id_str: String = row.try_get("id")?;
        let id = Uuid::parse_str(&id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let list_id_str: String = row.try_get("list_id")?;
        let list_id = Uuid::parse_str(&list_id_str).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;

        let completed_int: i64 = row.try_get("completed")?;

        Ok(DbItem {
            id,
            list_id,
            title: row.try_get("title")?,
            completed: completed_int != 0,
            position: row.try_get("position")?,
            notes: row.try_get("notes")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            field_times: FieldTimes {
                title: row.try_get("title_updated_at")?,
                completed: row.try_get("completed_updated_at")?,
                notes: row.try_get("notes_updated_at")?,
                position: row.try_get("position_updated_at")?,
            },
        })
    }
}

impl DbItem {
    pub fn to_item(&self) -> Item {
        Item {
            id: self.id,
            list_id: self.list_id,
            title: self.title.clone(),
            completed: self.completed,
            position: self.position.clone(),
            notes: self.notes.clone(),
            updated_at: self.updated_at,
            field_times: self.field_times,
        }
    }
}

/// Request to create a new item
#[derive(Debug, Deserialize)]
pub struct CreateItemRequest {
    pub title: String,
    #[serde(default)]
    pub notes: String,
}

/// Request to update an item
#[derive(Debug, Deserialize)]
pub struct UpdateItemRequest {
    pub title: Option<String>,
    pub completed: Option<bool>,
    pub position: Option<String>,
    pub notes: Option<String>,
}

/// Request to create a new list
#[derive(Debug, Deserialize)]
pub struct CreateListRequest {
    pub id: Uuid,
    pub name: String,
    pub position: String,
    pub is_default: bool,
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

/// One row of `GET /api/lists/{list_id}/tokens`: token metadata, never the token itself.
#[derive(Debug, Serialize)]
pub struct TokenSummary {
    pub id: i64,
    pub permission: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub created_by_device_id: Option<String>,
    /// True for the token that made the request.
    pub is_current: bool,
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
