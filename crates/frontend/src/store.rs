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
    network_online: RwSignal<bool>,
}

impl ItemStore {
    pub fn new(db: DbService, sync: SyncService, config: AppConfig) -> Self {
        let items = RwSignal::new(Vec::new());
        let pending_mutations = RwSignal::new(Vec::new());
        let initial_load_complete = RwSignal::new(false);
        let db_stored = StoredValue::new(db.clone());

        // Initialize network status signal
        let network_online = RwSignal::new(true);
        if let Some(window) = web_sys::window() {
            let online = window.navigator().on_line();
            network_online.set(online);
        }

        // Create WebSocket service to handle real-time sync
        let ws = WebSocketService::new({
            let db = db_stored;
            let pending_mutations = pending_mutations;
            move |mutation| {
                debug_log!("📥 Applying WebSocket mutation");

                // Apply mutation to local state
                items.update(|items| {
                    mutation.apply(items);
                });

                // Remove from pending queue (mutation confirmed by server)
                pending_mutations.update(|pending| {
                    let original_len = pending.len();
                    pending.retain(|m| !Self::mutations_equal(m, &mutation));
                    let removed = original_len - pending.len();
                    if removed > 0 {
                        debug_log!(
                            "✅ Removed {} mutation(s) from pending queue (confirmed by server)",
                            removed
                        );
                        // Persist updated queue
                        db.with_value(|db| {
                            db.save_pending_mutations(pending.clone());
                        });
                    }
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
            network_online,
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

        // Load pending mutations from previous session
        db.load_pending_mutations({
            let pending_mutations = pending_mutations;
            let _db = db_stored;
            move |mutations| {
                if !mutations.is_empty() {
                    debug_log!(
                        "📦 Restored {} pending mutations from previous session",
                        mutations.len()
                    );
                    pending_mutations.set(mutations);
                } else {
                    debug_log!("ℹ️  No pending mutations to restore");
                }
            }
        });

        // Set up network online/offline monitoring
        store.setup_network_monitoring();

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

        // ALWAYS queue mutation (will be removed when server confirms)
        self.pending_mutations.update(|pending| {
            pending.push(mutation.clone());
            debug_log!("📝 Queued mutation (pending: {})", pending.len());
            // Persist queue to survive browser reload
            self.db.with_value(|db| {
                db.save_pending_mutations(pending.clone());
            });
        });

        // Send via WebSocket if connected
        if self.ws.is_connected() {
            self.ws.send_mutation(mutation);
        } else {
            debug_log!("⚠️  WebSocket disconnected, will retry via HTTP sync");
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

    /// Set up network online/offline event listeners
    fn setup_network_monitoring(&self) {
        use wasm_bindgen::JsCast;
        use wasm_bindgen::closure::Closure;

        let window = match web_sys::window() {
            Some(w) => w,
            None => {
                debug_log!("⚠️  No window object available for network monitoring");
                return;
            }
        };

        // Check initial online status
        let online = window.navigator().on_line();
        self.network_online.set(online);
        debug_log!(
            "🌐 Initial network status: {}",
            if online { "ONLINE" } else { "OFFLINE" }
        );

        // Set up online event listener
        let store_for_online = *self;
        let network_signal = self.network_online;
        let online_callback =
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
                debug_log!("🌐 Network: ONLINE - triggering immediate sync");
                network_signal.set(true);
                store_for_online.trigger_immediate_sync();
            });

        let _ = window
            .add_event_listener_with_callback("online", online_callback.as_ref().unchecked_ref());
        online_callback.forget(); // Keep alive for lifetime of app

        // Set up offline event listener
        let network_signal_offline = self.network_online;
        let offline_callback =
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
                debug_log!("🌐 Network: OFFLINE - mutations will be queued");
                network_signal_offline.set(false);
            });

        let _ = window
            .add_event_listener_with_callback("offline", offline_callback.as_ref().unchecked_ref());
        offline_callback.forget(); // Keep alive for lifetime of app
    }

    /// Trigger immediate sync (called when network comes back online)
    fn trigger_immediate_sync(&self) {
        if !self.config.enable_server_sync.get_untracked() {
            return;
        }

        let pending = self.pending_mutations.get_untracked();
        if !pending.is_empty() {
            debug_log!("🔄 Immediate sync: {} pending mutations", pending.len());

            let sync = self.sync;
            let store_copy = *self;
            let pending_mutations = self.pending_mutations;
            let db = self.db;

            sync.sync(pending, move |server_mutations| {
                // HTTP sync successful - clear pending queue
                pending_mutations.set(Vec::new());
                debug_log!("✅ Immediate sync complete, cleared pending queue");

                // Persist cleared queue to IndexedDB
                db.with_value(|db| {
                    db.clear_pending_mutations();
                });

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

    fn start_periodic_sync(&self) {
        let sync = self.sync;
        let pending_mutations = self.pending_mutations;
        let store_copy = *self;
        let sync_enabled = self.config.enable_server_sync;
        let sync_interval = self.config.sync_interval_ms;
        let db = self.db;

        leptos::task::spawn_local(async move {
            loop {
                // Wait for sync interval
                gloo_timers::future::TimeoutFuture::new(sync_interval).await;

                // Only sync if enabled
                if !sync_enabled.get_untracked() {
                    continue;
                }

                // Get pending mutations (don't clear yet - wait for confirmation)
                let mutations = pending_mutations.with_untracked(|p| p.clone());

                if !mutations.is_empty() {
                    debug_log!(
                        "📤 Syncing {} mutations to server via HTTP",
                        mutations.len()
                    );

                    // Sync with server
                    sync.sync(mutations, move |server_mutations| {
                        // HTTP sync successful - clear pending queue
                        pending_mutations.set(Vec::new());
                        debug_log!("✅ HTTP sync complete, cleared pending queue");

                        // Persist cleared queue to IndexedDB
                        db.with_value(|db| {
                            db.clear_pending_mutations();
                        });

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

    /// Get the network online status signal
    pub fn is_online(&self) -> RwSignal<bool> {
        self.network_online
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
        // Use apply_mutation for consistency (handles queueing, persistence, WebSocket)
        self.apply_mutation(ItemMutation::UpdatePosition {
            id: item_id,
            position,
            updated_at: shared::current_timestamp_ms(),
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

    /// Compare two mutations for equality (used for deduplication)
    fn mutations_equal(a: &ItemMutation, b: &ItemMutation) -> bool {
        use ItemMutation::*;
        match (a, b) {
            (Add(item_a), Add(item_b)) => item_a.id == item_b.id,
            (UpdateTitle { id: id_a, .. }, UpdateTitle { id: id_b, .. }) => id_a == id_b,
            (SetComplete { id: id_a, .. }, SetComplete { id: id_b, .. }) => id_a == id_b,
            (UpdatePosition { id: id_a, .. }, UpdatePosition { id: id_b, .. }) => id_a == id_b,
            (Delete(id_a), Delete(id_b)) => id_a == id_b,
            _ => false,
        }
    }
}
