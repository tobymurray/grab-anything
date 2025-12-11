use crate::{config::AppConfig, db_service::DbService, sync_service::SyncService, ws_service::WebSocketService};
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
    ws: WebSocketService,
    pending_mutations: RwSignal<Vec<ItemMutation>>,
    initial_load_complete: RwSignal<bool>,
    config: AppConfig,
}

impl ItemStore {
    pub fn new(db: DbService, sync: SyncService, config: AppConfig) -> Self {
        let items = RwSignal::new(Vec::new());
        let pending_mutations = RwSignal::new(Vec::new());
        let initial_load_complete = RwSignal::new(false);
        let db_stored = StoredValue::new(db.clone());

        // Create WebSocket service to handle real-time sync
        let ws = WebSocketService::new({
            let items = items;
            let db = db_stored;
            move |mutation| {
                web_sys::console::log_1(&"📥 Applying WebSocket mutation".into());

                // Apply mutation to local state
                items.update(|items| {
                    mutation.apply(items);
                });

                // Persist to IndexedDB
                db.with_value(|db| match &mutation {
                    ItemMutation::Add(item) => {
                        db.add(item.clone());
                    }
                    ItemMutation::UpdateTitle { id, .. }
                    | ItemMutation::SetComplete { id, .. }
                    | ItemMutation::UpdatePosition { id, .. } => {
                        if let Some(item) = items
                            .with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                        {
                            db.update(item);
                        }
                    }
                    ItemMutation::Delete(id) => {
                        db.delete(*id);
                    }
                });
            }
        });

        let store = Self {
            items,
            db: db_stored,
            sync,
            ws,
            pending_mutations,
            initial_load_complete,
            config,
        };

        // Load initial items from IndexedDB first
        db.load_all({
            let items = items;
            let sync = sync;
            let initial_load_complete = initial_load_complete;
            let sync_enabled = config.enable_server_sync;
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
                // Only if sync is enabled
                if sync_enabled.get_untracked() {
                    web_sys::console::log_1(&"🔄 Fetching from server (sync enabled)".into());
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
                } else {
                    web_sys::console::log_1(&"⏸️  Server sync disabled, skipping initial fetch".into());
                }
            }
        });

        // Start periodic sync every 5 seconds (only if enabled)
        store.start_periodic_sync();

        store
    }

    /// Apply a mutation - this is the ONLY way to modify items
    pub fn apply_mutation(&self, mutation: ItemMutation) {
        web_sys::console::log_1(&format!("🔧 Applying local mutation: {:?}", mutation).into());

        // Apply to local state (use tracked update to notify UI)
        self.items.update(|items| {
            mutation.apply(items);
        });

        // Persist to database
        self.db.with_value(|db| match &mutation {
            ItemMutation::Add(item) => {
                web_sys::console::log_1(&format!("💾 Adding to DB: {}", item.title).into());
                db.add(item.clone());
            }
            ItemMutation::UpdateTitle { id, .. }
            | ItemMutation::SetComplete { id, .. }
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

        // Send mutation via WebSocket for real-time sync
        self.ws.send_mutation(mutation.clone());

        // Only use HTTP sync as fallback if WebSocket is disconnected
        if !self.ws.is_connected() {
            web_sys::console::log_1(&"⚠️  WebSocket disconnected, queuing for HTTP sync".into());
            self.pending_mutations.update(|pending| {
                pending.push(mutation);
            });
        }
    }

    /// Apply mutations from server (don't add to pending)
    fn apply_server_mutations(&self, mutations: Vec<ItemMutation>) {
        if mutations.is_empty() {
            return;
        }

        web_sys::console::log_1(
            &format!("🔄 Received {} mutations from server", mutations.len()).into(),
        );

        // Group mutations by item ID to keep only the latest position update per item
        let mut latest_mutations: std::collections::HashMap<Option<uuid::Uuid>, ItemMutation> =
            std::collections::HashMap::new();

        for mutation in mutations {
            match &mutation {
                ItemMutation::Add(item) => {
                    // Only apply if item doesn't exist
                    let exists = self
                        .items
                        .with_untracked(|items| items.iter().any(|i| i.id == item.id));

                    if !exists {
                        web_sys::console::log_1(&format!("  ✅ Will add: {}", item.title).into());
                        latest_mutations.insert(Some(item.id), mutation);
                    } else {
                        web_sys::console::log_1(
                            &format!("  ⏭️  Item already exists: {}", item.title).into(),
                        );
                    }
                }
                ItemMutation::UpdatePosition { id, .. } => {
                    // Keep only the latest position update for each item
                    latest_mutations.insert(Some(*id), mutation);
                }
                _ => {
                    latest_mutations.insert(None, mutation);
                }
            }
        }

        web_sys::console::log_1(
            &format!("  Applying {} unique mutations", latest_mutations.len()).into(),
        );

        // Apply the deduplicated mutations
        for (_key, mutation) in latest_mutations {
            web_sys::console::log_1(&format!("  Applying: {:?}", mutation).into());

            // Apply to local state (use tracked update to notify UI)
            self.items.update(|items| {
                mutation.apply(items);
            });

            // Persist to database
            self.db.with_value(|db| match &mutation {
                ItemMutation::Add(item) => {
                    db.add(item.clone());
                }
                ItemMutation::UpdateTitle { id, .. }
                | ItemMutation::SetComplete { id, .. }
                | ItemMutation::UpdatePosition { id, .. } => {
                    if let Some(item) = self
                        .items
                        .with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                    {
                        db.update(item);
                    }
                }
                ItemMutation::Delete(id) => {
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
        let sync_enabled = self.config.enable_server_sync;
        let sync_interval = self.config.sync_interval_ms;

        leptos::task::spawn_local(async move {
            loop {
                // Wait for sync interval
                gloo_timers::future::TimeoutFuture::new(sync_interval).await;

                // Only sync if enabled
                if !sync_enabled.get_untracked() {
                    continue;
                }

                // Get and clear pending mutations
                let mutations = pending_mutations.with_untracked(|p| p.clone());

                if !mutations.is_empty() {
                    pending_mutations.set(Vec::new());

                    web_sys::console::log_1(
                        &format!("📤 Syncing {} mutations to server", mutations.len()).into(),
                    );

                    // Sync with server
                    sync.sync(mutations, move |server_mutations| {
                        if !server_mutations.is_empty() {
                            web_sys::console::log_1(
                                &format!(
                                    "📥 Applying {} mutations from server",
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

    /// Get the app config
    pub fn config(&self) -> AppConfig {
        self.config
    }

    /// Trigger an immediate sync with the server
    pub fn trigger_sync(&self) {
        if !self.config.enable_server_sync.get_untracked() {
            web_sys::console::log_1(&"⏸️ Sync disabled, skipping trigger_sync".into());
            return;
        }

        web_sys::console::log_1(&"🔄 Triggering immediate sync...".into());

        // Fetch all items from server
        let items = self.items;
        self.sync.fetch_all(move |server_items| {
            web_sys::console::log_1(
                &format!("📥 Received {} items from server", server_items.len()).into(),
            );
            items.update(|local_items| {
                // Merge strategy: add server items that don't exist locally
                let mut added = 0;
                let mut updated = 0;

                for server_item in server_items {
                    if let Some(_local_item) = local_items.iter_mut().find(|i| i.id == server_item.id) {
                        // Item exists locally - could implement LWW (Last Write Wins) here
                        // For now, keep local version to avoid overwriting user changes
                        updated += 1;
                    } else {
                        // New item from server
                        local_items.push(server_item);
                        added += 1;
                    }
                }

                // Re-sort by position after merge
                local_items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());

                web_sys::console::log_1(
                    &format!(
                        "✅ Sync complete: {} new items, {} existing items",
                        added, updated
                    )
                    .into(),
                );
            });
        });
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
        // Get the current state and send the opposite value
        let new_state = self.items.with_untracked(|items| {
            items
                .iter()
                .find(|i| i.id == id)
                .map(|item| !item.completed)
                .unwrap_or(true) // Default to true if item not found
        });

        self.apply_mutation(ItemMutation::SetComplete {
            id,
            completed: new_state,
        });
    }

    /// Helper to apply a position update to an item
    fn apply_position_update(&self, item_id: Uuid, position: f64) {
        // Update the item's position
        self.items.update(|items| {
            if let Some(item) = items.iter_mut().find(|i| i.id == item_id) {
                item.position = position;
            }

            // Sort to reflect new order
            items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());

            // Log final state
            web_sys::console::log_1(&"📊 Final order:".into());
            for (idx, item) in items.iter().enumerate() {
                web_sys::console::log_1(
                    &format!("  [{}] {} (pos: {})", idx, item.title, item.position).into(),
                );
            }
        });

        // Persist to database
        self.db.with_value(|db| {
            if let Some(item) = self
                .items
                .with_untracked(|items| items.iter().find(|i| i.id == item_id).cloned())
            {
                db.update(item);
            }
        });

        // Add to pending mutations for sync
        self.pending_mutations.update(|pending| {
            pending.push(ItemMutation::UpdatePosition {
                id: item_id,
                position,
            });
        });
    }

    /// Reorder an item to appear between two items (or at start/end)
    /// before_id: None means start, after_id: None means end
    pub fn reorder_between(&self, dragged_id: Uuid, before_id: Option<Uuid>, after_id: Option<Uuid>) {
        let new_position = self.items.with_untracked(|items| {
            // Get positions of neighboring items
            let before_pos = before_id.and_then(|id| {
                items.iter().find(|i| i.id == id).map(|i| i.position)
            });

            let after_pos = after_id.and_then(|id| {
                items.iter().find(|i| i.id == id).map(|i| i.position)
            });

            let new_pos = match (before_pos, after_pos) {
                (Some(before), Some(after)) => {
                    // Between two items
                    (before + after) / 2.0
                }
                (Some(before), None) => {
                    // After last item
                    before + 1.0
                }
                (None, Some(after)) => {
                    // Before first item
                    (after / 2.0).max(0.1)
                }
                (None, None) => {
                    // Only item
                    1.0
                }
            };

            web_sys::console::log_1(
                &format!(
                    "🎯 Reordering between: before_pos={:?}, after_pos={:?}, new_pos={}",
                    before_pos, after_pos, new_pos
                )
                .into(),
            );

            Some(new_pos)
        });

        if let Some(position) = new_position {
            self.apply_position_update(dragged_id, position);
        }
    }

    /// Reorder an item to appear after a target item
    /// Uses position values instead of indices for robustness
    pub fn reorder_after(&self, dragged_id: Uuid, target_id: Uuid) {
        let new_position = self.items.with_untracked(|items| {
            // Find the target item's position
            let target_pos = items.iter().find(|i| i.id == target_id)?.position;

            // Find the next item after target
            let next_pos = items
                .iter()
                .filter(|i| i.position > target_pos && i.id != dragged_id)
                .min_by(|a, b| a.position.partial_cmp(&b.position).unwrap())
                .map(|i| i.position);

            // Calculate new position between target and next
            let new_pos = if let Some(next) = next_pos {
                (target_pos + next) / 2.0
            } else {
                // No item after target, place at end
                target_pos + 1.0
            };

            web_sys::console::log_1(
                &format!(
                    "🎯 Reordering after target: target_pos={}, next_pos={:?}, new_pos={}",
                    target_pos, next_pos, new_pos
                )
                .into(),
            );

            Some(new_pos)
        });

        if let Some(position) = new_position {
            self.apply_position_update(dragged_id, position);
        }
    }

    pub fn reorder_item(&self, id: Uuid, new_index: usize) {
        // First, optimistically update the UI immediately and capture the new position
        let mut new_position: Option<f64> = None;

        self.items.update(|items| {
            // Find the item being moved
            let item_index = items.iter().position(|i| i.id == id);
            if item_index.is_none() {
                web_sys::console::log_1(&format!("⚠️ Item {} not found for reordering", id).into());
                return;
            }

            let item_index = item_index.unwrap();

            // Log current state
            web_sys::console::log_1(
                &format!(
                    "📋 Reordering: item at index {} to index {}, total items: {}",
                    item_index,
                    new_index,
                    items.len()
                )
                .into(),
            );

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
                // Moving to start: use a position before the first item
                let first_pos = items[0].position;
                (first_pos / 2.0).max(0.1) // Ensure minimum position of 0.1
            } else if adjusted_index >= items.len() {
                // Moving to end: position after last item
                items[items.len() - 1].position + 1.0
            } else {
                // Moving between items: average of neighbors
                let prev_pos = items[adjusted_index - 1].position;
                let next_pos = items[adjusted_index].position;
                (prev_pos + next_pos) / 2.0
            };

            web_sys::console::log_1(
                &format!(
                    "🎯 New position: {} (adjusted_index: {})",
                    new_pos, adjusted_index
                )
                .into(),
            );

            // Update item's position
            item.position = new_pos;
            new_position = Some(new_pos);

            // Insert at new position
            items.insert(adjusted_index.min(items.len()), item);

            // CRITICAL: Sort by position to ensure array order matches position values
            // This prevents index mismatches on subsequent reorders
            items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());

            // Log final state for debugging
            web_sys::console::log_1(&"📊 Final order after sort:".into());
            for (idx, item) in items.iter().enumerate() {
                web_sys::console::log_1(
                    &format!("  [{}] {} (pos: {})", idx, item.title, item.position).into(),
                );
            }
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
