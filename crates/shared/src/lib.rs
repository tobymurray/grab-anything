use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: Uuid,
    pub list_id: Uuid, // Required, non-null
    pub title: String,
    pub completed: bool,
    pub position: f64,
    /// Timestamp of last update in milliseconds since Unix epoch
    /// Used for Last-Write-Wins conflict resolution
    pub updated_at: i64,
}

impl Item {
    pub fn new(list_id: Uuid, title: impl Into<String>, position: f64) -> Self {
        Self::new_with_timestamp(list_id, title, position, current_timestamp_ms())
    }

    pub fn new_with_timestamp(
        list_id: Uuid,
        title: impl Into<String>,
        position: f64,
        updated_at: i64,
    ) -> Self {
        Self {
            id: Uuid::now_v7(),
            list_id,
            title: title.into(),
            completed: false,
            position,
            updated_at,
        }
    }
}

/// Get current timestamp in milliseconds since Unix epoch
/// This is portable across WASM and native Rust
#[cfg(target_arch = "wasm32")]
pub fn current_timestamp_ms() -> i64 {
    js_sys::Date::now() as i64
}

#[cfg(not(target_arch = "wasm32"))]
pub fn current_timestamp_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggedMutation {
    pub id: Uuid,
    pub client_id: Uuid,
    pub ts: u64,
    pub mutation: ItemMutation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ItemMutation {
    /// Add a new item (Item already contains updated_at)
    Add(Item),
    /// Update an item's title with Last-Write-Wins conflict resolution
    UpdateTitle {
        id: Uuid,
        title: String,
        updated_at: i64,
    },
    /// Set completion status with Last-Write-Wins conflict resolution
    SetComplete {
        id: Uuid,
        completed: bool,
        updated_at: i64,
    },
    /// Update position with Last-Write-Wins conflict resolution
    UpdatePosition {
        id: Uuid,
        position: f64,
        updated_at: i64,
    },
    /// Delete an item (deletes don't need timestamps - last delete always wins)
    Delete(Uuid),
}

impl ItemMutation {
    /// Apply this mutation to a list of items using Last-Write-Wins conflict resolution
    ///
    /// Returns whether the mutation was applied (true) or rejected due to timestamp (false)
    pub fn apply(&self, items: &mut Vec<Item>) -> bool {
        match self {
            ItemMutation::Add(item) => {
                // Only add if item doesn't already exist (idempotent)
                if !items.iter().any(|i| i.id == item.id) {
                    items.push(item.clone());
                    // Re-sort by position after adding
                    items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
                    true
                } else {
                    // Item already exists - this is okay, just means duplicate add
                    false
                }
            }
            ItemMutation::UpdateTitle {
                id,
                title,
                updated_at,
            } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    // Last-Write-Wins: only apply if this mutation is newer
                    if *updated_at > item.updated_at {
                        item.title = title.clone();
                        item.updated_at = *updated_at;
                        true
                    } else {
                        // Mutation is older than current state, ignore it
                        false
                    }
                } else {
                    // Item doesn't exist, can't update
                    false
                }
            }
            ItemMutation::SetComplete {
                id,
                completed,
                updated_at,
            } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    // Last-Write-Wins: only apply if this mutation is newer
                    if *updated_at > item.updated_at {
                        item.completed = *completed;
                        item.updated_at = *updated_at;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            ItemMutation::UpdatePosition {
                id,
                position,
                updated_at,
            } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    // Last-Write-Wins: only apply if this mutation is newer
                    if *updated_at > item.updated_at {
                        item.position = *position;
                        item.updated_at = *updated_at;
                        // Re-sort by position after update
                        items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            ItemMutation::Delete(id) => {
                let before_len = items.len();
                items.retain(|i| i.id != *id);
                // Return true if we actually deleted something
                items.len() < before_len
            }
        }
    }
}
