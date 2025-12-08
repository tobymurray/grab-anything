use crate::{db_service::DbService, mutation::ItemMutation};
use leptos::prelude::*;
use shared::Item;
use uuid::Uuid;

/// Centralized store for item management
/// All mutations go through here - single source of truth
#[derive(Clone, Copy)]
pub struct ItemStore {
    items: RwSignal<Vec<Item>>,
    db: StoredValue<DbService>,
}

impl ItemStore {
    pub fn new(db: DbService) -> Self {
        let items = RwSignal::new(Vec::new());
        let db_stored = StoredValue::new(db.clone());

        // Load initial items
        db.load_all({
            move |loaded| {
                items.set(loaded);
            }
        });

        Self {
            items,
            db: db_stored,
        }
    }

    /// Apply a mutation - this is the ONLY way to modify items
    pub fn apply_mutation(&self, mutation: ItemMutation) {
        // Apply to local state
        self.items.update(|items| {
            mutation.apply(items);
        });

        // Persist to database
        self.db.with_value(|db| match &mutation {
            ItemMutation::Add(item) => db.add(item.clone()),
            ItemMutation::UpdateTitle { id, .. } | ItemMutation::ToggleComplete(id) => {
                // Get the full item to persist (already updated in state)
                if let Some(item) = self
                    .items
                    .with(|items| items.iter().find(|i| i.id == *id).cloned())
                {
                    db.update(item);
                }
            }
            ItemMutation::Delete(id) => db.delete(*id),
        });

        // TODO: Send to CRDT sync layer here
        // self.sync.send_mutation(mutation);
    }

    /// Get read-only access to items
    pub fn items(&self) -> RwSignal<Vec<Item>> {
        self.items
    }

    /// Helper methods for common operations
    pub fn add_item(&self, title: String) {
        let item = Item {
            id: Uuid::new_v4(),
            title,
            completed: false,
        };
        self.apply_mutation(ItemMutation::Add(item));
    }

    pub fn update_title(&self, id: Uuid, title: String) {
        self.apply_mutation(ItemMutation::UpdateTitle { id, title });
    }

    pub fn toggle_complete(&self, id: Uuid) {
        self.apply_mutation(ItemMutation::ToggleComplete(id));
    }

    pub fn delete_item(&self, id: Uuid) {
        self.apply_mutation(ItemMutation::Delete(id));
    }

    pub fn delete_completed(&self) {
        let completed_ids: Vec<Uuid> = self
            .items
            .with(|items| items.iter().filter(|i| i.completed).map(|i| i.id).collect());

        for id in completed_ids {
            self.delete_item(id);
        }
    }
}
