use serde::{Deserialize, Serialize};
use shared::Item;
use uuid::Uuid;

/// All possible mutations to the item list
/// This will be the single source of truth for changes
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ItemMutation {
    Add(Item),
    UpdateTitle { id: Uuid, title: String },
    ToggleComplete(Uuid),
    Delete(Uuid),
}

impl ItemMutation {
    /// Apply this mutation to a list of items
    pub fn apply(&self, items: &mut Vec<Item>) {
        match self {
            ItemMutation::Add(item) => {
                items.insert(0, item.clone());
            }
            ItemMutation::UpdateTitle { id, title } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.title = title.clone();
                }
            }
            ItemMutation::ToggleComplete(id) => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.completed = !item.completed;
                }
            }
            ItemMutation::Delete(id) => {
                items.retain(|i| i.id != *id);
            }
        }
    }

    /// Get the item ID this mutation affects (if applicable)
    pub fn item_id(&self) -> Option<Uuid> {
        match self {
            ItemMutation::Add(item) => Some(item.id),
            ItemMutation::UpdateTitle { id, .. } => Some(*id),
            ItemMutation::ToggleComplete(id) => Some(*id),
            ItemMutation::Delete(id) => Some(*id),
        }
    }
}
