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

/// List represents a collection of items
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct List {
    pub id: Uuid,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub position: f64,
    pub is_default: bool,
}

impl List {
    pub fn new(name: impl Into<String>, position: f64, is_default: bool) -> Self {
        let now = current_timestamp_ms();
        Self {
            id: Uuid::now_v7(),
            name: name.into(),
            created_at: now,
            updated_at: now,
            position,
            is_default,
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

/// Unified mutation enum for both lists and items
/// All mutations are idempotent - applying multiple times has the same effect as applying once
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Mutation {
    // List mutations
    ListAdd(List),
    ListUpdateName { id: Uuid, name: String },
    ListUpdatePosition { id: Uuid, position: f64 },
    ListDelete(Uuid),

    // Item mutations
    ItemAdd(Item),
    ItemUpdateTitle { id: Uuid, title: String },
    ItemSetComplete { id: Uuid, completed: bool },
    ItemUpdatePosition { id: Uuid, position: f64 },
    ItemDelete(Uuid),
}

impl Mutation {
    /// Apply mutation to in-memory list state (idempotent)
    pub fn apply_to_lists(&self, lists: &mut Vec<List>) {
        match self {
            Mutation::ListAdd(list) => {
                // Only add if list doesn't already exist (idempotent)
                if !lists.iter().any(|l| l.id == list.id) {
                    lists.push(list.clone());
                    // Re-sort by position
                    lists.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
                }
            }
            Mutation::ListUpdateName { id, name } => {
                if let Some(list) = lists.iter_mut().find(|l| l.id == *id) {
                    list.name = name.clone();
                    list.updated_at = current_timestamp_ms();
                }
            }
            Mutation::ListUpdatePosition { id, position } => {
                if let Some(list) = lists.iter_mut().find(|l| l.id == *id) {
                    list.position = *position;
                    list.updated_at = current_timestamp_ms();
                    // Re-sort by position
                    lists.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
                }
            }
            Mutation::ListDelete(id) => {
                lists.retain(|l| l.id != *id);
            }
            _ => {} // Item mutations don't affect lists
        }
    }

    /// Apply mutation to in-memory item state (idempotent)
    pub fn apply_to_items(&self, items: &mut Vec<Item>) {
        match self {
            Mutation::ItemAdd(item) => {
                // Only add if item doesn't already exist (idempotent)
                if !items.iter().any(|i| i.id == item.id) {
                    items.push(item.clone());
                    // Re-sort by position
                    items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
                }
            }
            Mutation::ItemUpdateTitle { id, title } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.title = title.clone();
                    item.updated_at = current_timestamp_ms();
                }
            }
            Mutation::ItemSetComplete { id, completed } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.completed = *completed;
                    item.updated_at = current_timestamp_ms();
                }
            }
            Mutation::ItemUpdatePosition { id, position } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.position = *position;
                    item.updated_at = current_timestamp_ms();
                    // Re-sort by position
                    items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
                }
            }
            Mutation::ItemDelete(id) => {
                items.retain(|i| i.id != *id);
            }
            _ => {} // List mutations don't affect items
        }
    }

    /// Get the target ID of this mutation (either list or item)
    pub fn target_id(&self) -> Uuid {
        match self {
            Mutation::ListAdd(list) => list.id,
            Mutation::ListUpdateName { id, .. } => *id,
            Mutation::ListUpdatePosition { id, .. } => *id,
            Mutation::ListDelete(id) => *id,
            Mutation::ItemAdd(item) => item.id,
            Mutation::ItemUpdateTitle { id, .. } => *id,
            Mutation::ItemSetComplete { id, .. } => *id,
            Mutation::ItemUpdatePosition { id, .. } => *id,
            Mutation::ItemDelete(id) => *id,
        }
    }

    /// Get the list_id if this mutation affects an item
    pub fn list_id(&self) -> Option<Uuid> {
        match self {
            Mutation::ItemAdd(item) => Some(item.list_id),
            _ => None,
        }
    }

    /// Get the mutation type as a string for logging
    pub fn mutation_type(&self) -> &'static str {
        match self {
            Mutation::ListAdd(_) => "ListAdd",
            Mutation::ListUpdateName { .. } => "ListUpdateName",
            Mutation::ListUpdatePosition { .. } => "ListUpdatePosition",
            Mutation::ListDelete(_) => "ListDelete",
            Mutation::ItemAdd(_) => "ItemAdd",
            Mutation::ItemUpdateTitle { .. } => "ItemUpdateTitle",
            Mutation::ItemSetComplete { .. } => "ItemSetComplete",
            Mutation::ItemUpdatePosition { .. } => "ItemUpdatePosition",
            Mutation::ItemDelete(_) => "ItemDelete",
        }
    }
}
