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

#[cfg(test)]
mod tests {
    use super::*;
    use shared::Item;
    use uuid::Uuid;

    #[test]
    fn test_mutation_add() {
        let mut items = vec![];
        let item = Item {
            id: Uuid::new_v4(),
            title: "Test".to_string(),
            completed: false,
        };

        ItemMutation::Add(item.clone()).apply(&mut items);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Test");
    }

    #[test]
    fn test_mutation_toggle() {
        let id = Uuid::new_v4();
        let mut items = vec![Item {
            id,
            title: "Test".to_string(),
            completed: false,
        }];

        ItemMutation::ToggleComplete(id).apply(&mut items);

        assert!(items[0].completed);
    }

    #[test]
    fn test_mutation_update_title() {
        let id = Uuid::new_v4();
        let mut items = vec![Item {
            id,
            title: "Old".to_string(),
            completed: false,
        }];

        ItemMutation::UpdateTitle {
            id,
            title: "New".to_string(),
        }
        .apply(&mut items);

        assert_eq!(items[0].title, "New");
    }

    #[test]
    fn test_mutation_delete() {
        let id = Uuid::new_v4();
        let mut items = vec![Item {
            id,
            title: "Test".to_string(),
            completed: false,
        }];

        ItemMutation::Delete(id).apply(&mut items);

        assert_eq!(items.len(), 0);
    }
}
