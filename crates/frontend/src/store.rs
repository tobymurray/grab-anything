use crate::{
    config::AppConfig, db_service::DbService, sync_service::SyncService,
    ws_service::WebSocketService,
};
use leptos::logging::debug_log;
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
            let db = db_stored;
            move |mutation| {
                debug_log!("📥 Applying WebSocket mutation");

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
            let sync_enabled = config.enable_server_sync;
            move |loaded| {
                debug_log!("📦 Loaded {} items from IndexedDB", loaded.len());

                // Only set items if we actually loaded something, or if this is truly the first load
                if !loaded.is_empty() {
                    items.set(loaded);
                } else {
                    debug_log!("ℹ️  No items in IndexedDB, starting fresh");
                }

                initial_load_complete.set(true);

                // After loading from IndexedDB, fetch from server in background and merge
                // This happens asynchronously without blocking the UI
                // Only if sync is enabled
                if sync_enabled.get_untracked() {
                    debug_log!("🔄 Fetching from server (sync enabled)");
                    sync.fetch_all({
                        let items = items;
                        move |server_items| {
                            debug_log!("Received {} items from server", server_items.len());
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

                                debug_log!(
                                    "Merged server data: {} new items, {} existing items",
                                    added,
                                    updated
                                );
                            });
                        }
                    });
                } else {
                    debug_log!("⏸️  Server sync disabled, skipping initial fetch");
                }
            }
        });

        // Start periodic sync every 5 seconds (only if enabled)
        store.start_periodic_sync();

        store
    }

    /// Apply a mutation - this is the ONLY way to modify items
    pub fn apply_mutation(&self, mutation: ItemMutation) {
        debug_log!("🔧 Applying local mutation: {:?}", mutation);

        // Apply to local state (use tracked update to notify UI)
        self.items.update(|items| {
            mutation.apply(items);
        });

        // Persist to database
        self.db.with_value(|db| match &mutation {
            ItemMutation::Add(item) => {
                debug_log!("💾 Adding to DB: {}", item.title);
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
                    debug_log!("📝 Updating in DB: {}", item.title);
                    db.update(item);
                }
            }
            ItemMutation::Delete(id) => {
                debug_log!("🗑️  Deleting from DB: {:?}", id);
                db.delete(*id);
            }
        });

        // Send mutation via WebSocket for real-time sync
        self.ws.send_mutation(mutation.clone());

        // Only use HTTP sync as fallback if WebSocket is disconnected
        if !self.ws.is_connected() {
            debug_log!("⚠️  WebSocket disconnected, queuing for HTTP sync");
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

        debug_log!("🔄 Received {} mutations from server", mutations.len());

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
                        debug_log!("  ✅ Will add: {}", item.title);
                        latest_mutations.insert(Some(item.id), mutation);
                    } else {
                        debug_log!("  ⏭️  Item already exists: {}", item.title);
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

        debug_log!("  Applying {} unique mutations", latest_mutations.len());

        // Apply the deduplicated mutations
        for (_key, mutation) in latest_mutations {
            debug_log!("  Applying: {:?}", mutation);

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

        debug_log!("✅ Server mutations applied");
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

                    debug_log!("📤 Syncing {} mutations to server", mutations.len(),);

                    // Sync with server
                    sync.sync(mutations, move |server_mutations| {
                        if !server_mutations.is_empty() {
                            debug_log!(
                                "📥 Applying {} mutations from server",
                                server_mutations.len()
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
            debug_log!("⏸️ Sync disabled, skipping trigger_sync");
            return;
        }

        debug_log!("🔄 Triggering immediate sync...");

        // Fetch all items from server
        let items = self.items;
        self.sync.fetch_all(move |server_items| {
            debug_log!("📥 Received {} items from server", server_items.len());
            items.update(|local_items| {
                // Merge strategy: add server items that don't exist locally
                let mut added = 0;
                let mut updated = 0;

                for server_item in server_items {
                    if let Some(_local_item) =
                        local_items.iter_mut().find(|i| i.id == server_item.id)
                    {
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

                debug_log!(
                    "✅ Sync complete: {} new items, {} existing items",
                    added,
                    updated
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
            id: Uuid::now_v7(),
            title,
            completed: false,
            position: max_position + 1.0,
            updated_at: shared::current_timestamp_ms(),
        };
        self.apply_mutation(ItemMutation::Add(item));
    }

    pub fn update_title(&self, id: Uuid, title: String) {
        self.apply_mutation(ItemMutation::UpdateTitle {
            id,
            title,
            updated_at: shared::current_timestamp_ms(),
        });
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
            updated_at: shared::current_timestamp_ms(),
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
            debug_log!("📊 Final order:");
            for (idx, item) in items.iter().enumerate() {
                debug_log!("  [{}] {} (pos: {})", idx, item.title, item.position);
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
                updated_at: shared::current_timestamp_ms(),
            });
        });
    }

    /// Reorder an item to appear between two items (or at start/end)
    /// before_id: None means start, after_id: None means end
    pub fn reorder_between(
        &self,
        dragged_id: Uuid,
        before_id: Option<Uuid>,
        after_id: Option<Uuid>,
    ) {
        let new_position = self.items.with_untracked(|items| {
            // Get positions of neighboring items
            let before_pos =
                before_id.and_then(|id| items.iter().find(|i| i.id == id).map(|i| i.position));

            let after_pos =
                after_id.and_then(|id| items.iter().find(|i| i.id == id).map(|i| i.position));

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

            debug_log!(
                "🎯 Reordering between: before_pos={:?}, after_pos={:?}, new_pos={}",
                before_pos,
                after_pos,
                new_pos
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

            debug_log!(
                "🎯 Reordering after target: target_pos={}, next_pos={:?}, new_pos={}",
                target_pos,
                next_pos,
                new_pos
            );

            Some(new_pos)
        });

        if let Some(position) = new_position {
            self.apply_position_update(dragged_id, position);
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
