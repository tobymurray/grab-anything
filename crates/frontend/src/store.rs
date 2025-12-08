use crate::{db_service::DbService, mutation::ItemMutation, sync_service::SyncService};
use leptos::prelude::*;
use shared::Item;
use uuid::Uuid;

/// Centralized store for item management
/// All mutations go through here - single source of truth
#[derive(Clone, Copy)]
pub struct ItemStore {
    items: RwSignal<Vec<Item>>,
    db: StoredValue<DbService>,
    sync: SyncService,
    pending_mutations: RwSignal<Vec<ItemMutation>>,
}

impl ItemStore {
    pub fn new(db: DbService, sync: SyncService) -> Self {
        let items = RwSignal::new(Vec::new());
        let pending_mutations = RwSignal::new(Vec::new());
        let db_stored = StoredValue::new(db.clone());

        let store = Self {
            items,
            db: db_stored,
            sync,
            pending_mutations,
        };

        // Load initial items from IndexedDB first
        db.load_all({
            let items = items;
            let sync = sync;
            move |loaded| {
                web_sys::console::log_1(
                    &format!("Loaded {} items from IndexedDB", loaded.len()).into(),
                );
                items.set(loaded);

                // After loading from IndexedDB, fetch from server and merge
                sync.fetch_all({
                    let items = items;
                    move |server_items| {
                        web_sys::console::log_1(
                            &format!("Received {} items from server", server_items.len()).into(),
                        );
                        items.update(|local_items| {
                            // Merge: add server items that don't exist locally
                            let mut added = 0;
                            for server_item in server_items {
                                if !local_items.iter().any(|i| i.id == server_item.id) {
                                    local_items.push(server_item);
                                    added += 1;
                                }
                            }
                            web_sys::console::log_1(
                                &format!("Added {} new items from server", added).into(),
                            );
                        });
                    }
                });
            }
        });

        // Start periodic sync every 5 seconds
        store.start_periodic_sync();

        store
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

        // Add to pending mutations for next sync
        self.pending_mutations.update(|pending| {
            pending.push(mutation);
        });
    }

    /// Apply mutations from server (don't add to pending)
    fn apply_server_mutations(&self, mutations: Vec<ItemMutation>) {
        for mutation in mutations {
            // Apply to local state
            self.items.update(|items| {
                mutation.apply(items);
            });

            // Persist to database
            self.db.with_value(|db| match &mutation {
                ItemMutation::Add(item) => db.add(item.clone()),
                ItemMutation::UpdateTitle { id, .. } | ItemMutation::ToggleComplete(id) => {
                    if let Some(item) = self
                        .items
                        .with(|items| items.iter().find(|i| i.id == *id).cloned())
                    {
                        db.update(item);
                    }
                }
                ItemMutation::Delete(id) => db.delete(*id),
            });
        }
    }

    fn start_periodic_sync(&self) {
        let sync = self.sync;
        let pending_mutations = self.pending_mutations;
        let store_copy = *self;

        leptos::task::spawn_local(async move {
            loop {
                // Wait 5 seconds
                gloo_timers::future::TimeoutFuture::new(5000).await;

                // Get and clear pending mutations
                let mutations = pending_mutations.with_untracked(|p| p.clone());

                if !mutations.is_empty() {
                    pending_mutations.set(Vec::new());

                    // Sync with server
                    sync.sync(mutations, move |server_mutations| {
                        store_copy.apply_server_mutations(server_mutations);
                    });
                }
            }
        });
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
