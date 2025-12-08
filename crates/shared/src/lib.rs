use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: Uuid,
    pub title: String,
    pub completed: bool,
}

impl Item {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: Uuid::now_v7(),
            title: title.into(),
            completed: false,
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
    ToggleComplete(Uuid),
    Delete(Uuid),
}
