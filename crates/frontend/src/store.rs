use crate::{db_service::DbService, sync_service::SyncService};
use leptos::prelude::*;
use shared::Item;
use shared::ItemMutation;
use uuid::Uuid;

/// Centralized store for item management
/// All mutations go through here - single source of truth
#[derive(Clone, Copy)]
pub struct ItemStore {
    items: RwSignal<Vec<Item>>,
    db: StoredValue<DbService>,
    sync: SyncService,
    pending_mutations: RwSignal<Vec<ItemMutation>>,
    initial_load_complete: RwSignal<bool>,
}

impl ItemStore {
    pub fn new(db: DbService, sync: SyncService) -> Self {
        let items = RwSignal::new(Vec::new());
        let pending_mutations = RwSignal::new(Vec::new());
        let initial_load_complete = RwSignal::new(false);
        let db_stored = StoredValue::new(db.clone());

        let store = Self {
            items,
            db: db_stored,
            sync,
            pending_mutations,
            initial_load_complete,
        };

        // Load initial items from IndexedDB first
        db.load_all({
            let items = items;
            let sync = sync;
            let initial_load_complete = initial_load_complete;
            move |loaded| {
                web_sys::console::log_1(
                    &format!("📦 Loaded {} items from IndexedDB", loaded.len()).into(),
                );

                // Only set items if we actually loaded something, or if this is truly the first load
                if !loaded.is_empty() {
                    items.set(loaded);
                } else {
                    web_sys::console::log_1(&"ℹ️  No items in IndexedDB, starting fresh".into());
                }

                initial_load_complete.set(true);

                // After loading from IndexedDB, fetch from server in background and merge
                // This happens asynchronously without blocking the UI
                sync.fetch_all({
                    let items = items;
                    move |server_items| {
                        web_sys::console::log_1(
                            &format!("Received {} items from server", server_items.len()).into(),
                        );
                        items.update(|local_items| {
                            // Merge strategy: add server items that don't exist locally
                            // and update items that exist but may have been modified on server
                            let mut added = 0;
                            let mut updated = 0;

                            for server_item in server_items {
                                if local_items.iter().any(|i| i.id == server_item.id) {
                                    // Item exists locally - could implement LWW (Last Write Wins) here
                                    // For now, keep local version to avoid overwriting user changes
                                    // In a full CRDT, you'd compare timestamps
                                    updated += 1;
                                } else {
                                    // New item from server
                                    local_items.push(server_item);
                                    added += 1;
                                }
                            }

                            // Re-sort by position after merge
                            local_items
                                .sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());

                            web_sys::console::log_1(
                                &format!(
                                    "Merged server data: {} new items, {} existing items",
                                    added, updated
                                )
                                .into(),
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
        web_sys::console::log_1(&format!("🔧 Applying local mutation: {:?}", mutation).into());

        // Apply to local state (use untracked for manual mutations)
        self.items.update_untracked(|items| {
            mutation.apply(items);
        });

        // Persist to database
        self.db.with_value(|db| match &mutation {
            ItemMutation::Add(item) => {
                web_sys::console::log_1(&format!("💾 Adding to DB: {}", item.title).into());
                db.add(item.clone());
            }
            ItemMutation::UpdateTitle { id, .. }
            | ItemMutation::ToggleComplete(id)
            | ItemMutation::UpdatePosition { id, .. } => {
                // Get the full item to persist (already updated in state)
                if let Some(item) = self
                    .items
                    .with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                {
                    web_sys::console::log_1(&format!("📝 Updating in DB: {}", item.title).into());
                    db.update(item);
                }
            }
            ItemMutation::Delete(id) => {
                web_sys::console::log_1(&format!("🗑️  Deleting from DB: {:?}", id).into());
                db.delete(*id);
            }
        });

        // Add to pending mutations for next sync
        self.pending_mutations.update(|pending| {
            pending.push(mutation);
        });
    }

    /// Apply mutations from server (don't add to pending)
    fn apply_server_mutations(&self, mutations: Vec<ItemMutation>) {
        web_sys::console::log_1(
            &format!("🔄 Applying {} server mutations", mutations.len()).into(),
        );

        for mutation in mutations {
            web_sys::console::log_1(&format!("  Applying: {:?}", mutation).into());

            // Apply to local state (use untracked to avoid triggering reactive tracking)
            self.items.update_untracked(|items| {
                mutation.apply(items);
            });

            // Persist to database
            self.db.with_value(|db| match &mutation {
                ItemMutation::Add(item) => {
                    web_sys::console::log_1(&format!("  💾 Saving to DB: {}", item.title).into());
                    db.add(item.clone());
                }
                ItemMutation::UpdateTitle { id, .. }
                | ItemMutation::ToggleComplete(id)
                | ItemMutation::UpdatePosition { id, .. } => {
                    if let Some(item) = self
                        .items
                        .with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                    {
                        web_sys::console::log_1(
                            &format!("  📝 Updating in DB: {}", item.title).into(),
                        );
                        db.update(item);
                    }
                }
                ItemMutation::Delete(id) => {
                    web_sys::console::log_1(&format!("  🗑️  Deleting from DB: {:?}", id).into());
                    db.delete(*id);
                }
            });
        }

        web_sys::console::log_1(&"✅ Server mutations applied".into());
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
                        if !server_mutations.is_empty() {
                            web_sys::console::log_1(
                                &format!(
                                    "Applying {} mutations from server",
                                    server_mutations.len()
                                )
                                .into(),
                            );
                            store_copy.apply_server_mutations(server_mutations);
                        }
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
        // Get the highest position
        let max_position = self
            .items
            .with(|items| items.iter().map(|i| i.position).fold(0.0, f64::max));

        let item = Item {
            id: Uuid::new_v4(),
            title,
            completed: false,
            position: max_position + 1.0,
        };
        self.apply_mutation(ItemMutation::Add(item));
    }

    pub fn update_title(&self, id: Uuid, title: String) {
        self.apply_mutation(ItemMutation::UpdateTitle { id, title });
    }

    pub fn toggle_complete(&self, id: Uuid) {
        self.apply_mutation(ItemMutation::ToggleComplete(id));
    }

    pub fn reorder_item(&self, id: Uuid, new_index: usize) {
        // First, optimistically update the UI immediately and capture the new position
        let mut new_position: Option<f64> = None;

        self.items.update_untracked(|items| {
            // Find the item being moved
            let item_index = items.iter().position(|i| i.id == id);
            if item_index.is_none() {
                return;
            }

            let item_index = item_index.unwrap();

            // Remove the item from its current position
            let mut item = items.remove(item_index);

            // Adjust target index if needed (removing shifts indices)
            let adjusted_index = if new_index > item_index {
                new_index.saturating_sub(1)
            } else {
                new_index
            };

            // Calculate new position based on neighbors at target location
            let new_pos = if items.is_empty() {
                1.0
            } else if adjusted_index == 0 {
                // Moving to start: position before first item
                items[0].position / 2.0
            } else if adjusted_index >= items.len() {
                // Moving to end: position after last item
                items[items.len() - 1].position + 1.0
            } else {
                // Moving between items: average of neighbors
                let prev_pos = items[adjusted_index - 1].position;
                let next_pos = items[adjusted_index].position;
                (prev_pos + next_pos) / 2.0
            };

            // Update item's position
            item.position = new_pos;
            new_position = Some(new_pos);

            // Insert at new position
            items.insert(adjusted_index.min(items.len()), item);
        });

        // Then send the mutation to persist and sync
        if let Some(position) = new_position {
            // Add to pending mutations but don't re-apply (we already updated)
            self.pending_mutations.update(|pending| {
                pending.push(ItemMutation::UpdatePosition { id, position });
            });

            // Persist to database (use untracked to avoid creating reactive dependency)
            self.db.with_value(|db| {
                if let Some(item) = self
                    .items
                    .with_untracked(|items| items.iter().find(|i| i.id == id).cloned())
                {
                    db.update(item);
                }
            });
        }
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
