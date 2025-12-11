use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: Uuid,
    pub title: String,
    pub completed: bool,
    pub position: f64,
}

impl Item {
    pub fn new(title: impl Into<String>, position: f64) -> Self {
        Self {
            id: Uuid::now_v7(),
            title: title.into(),
            completed: false,
            position,
        }
    }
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
    Add(Item),
    UpdateTitle { id: Uuid, title: String },
    SetComplete { id: Uuid, completed: bool },
    UpdatePosition { id: Uuid, position: f64 },
    Delete(Uuid),
}

impl ItemMutation {
    /// Apply this mutation to a list of items
    pub fn apply(&self, items: &mut Vec<Item>) {
        match self {
            ItemMutation::Add(item) => {
                // Only add if item doesn't already exist (idempotent)
                if !items.iter().any(|i| i.id == item.id) {
                    items.push(item.clone());
                    // Re-sort by position after adding
                    items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
                }
            }
            ItemMutation::UpdateTitle { id, title } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.title = title.clone();
                }
            }
            ItemMutation::SetComplete { id, completed } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.completed = *completed;
                }
            }
            ItemMutation::UpdatePosition { id, position } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.position = *position;
                }
                // Re-sort by position after update
                items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
            }
            ItemMutation::Delete(id) => {
                items.retain(|i| i.id != *id);
            }
        }
    }
}
