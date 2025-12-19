use crate::{
    config::AppConfig,
    db_service::DbService,
    device_id,
    sync_service::{SyncError, SyncService},
    ws_service::WebSocketService,
};
use leptos::logging::debug_log;
use leptos::prelude::*;
use shared::{Item, ItemMutation, List, Mutation};
use uuid::Uuid;

/// Centralized store for item management
/// All mutations go through here - single source of truth
#[derive(Clone, Copy)]
pub struct ItemStore {
    pub items: RwSignal<Vec<Item>>,
    pub lists: RwSignal<Vec<List>>,
    db: StoredValue<DbService>,
    sync: SyncService,
    ws: WebSocketService,
    /// Pending mutations to sync (unified: lists + items)
    /// Sorted by dependency before syncing (lists first, then items)
    pending_mutations: RwSignal<Vec<Mutation>>,
    /// Mutations that failed permanently (non-retriable errors)
    /// These need user intervention or special handling
    failed_mutations: RwSignal<Vec<(Mutation, SyncError)>>,
    config: AppConfig,
    network_online: RwSignal<bool>,
    current_list_id: RwSignal<Uuid>,
    /// Stable device identifier for mutation ordering
    device_id: StoredValue<String>,
    /// Per-device monotonic counter for mutation ordering
    sequence_number: RwSignal<i64>,
}

impl ItemStore {
    pub fn new(db: DbService, sync: SyncService, config: AppConfig) -> Self {
        let items = RwSignal::new(Vec::new());
        let lists = RwSignal::new(Vec::new());
        let pending_mutations = RwSignal::new(Vec::new());
        let failed_mutations = RwSignal::new(Vec::new());
        let db_stored = StoredValue::new(db.clone());

        // Initialize network status signal
        let network_online = RwSignal::new(true);
        if let Some(window) = web_sys::window() {
            let online = window.navigator().on_line();
            network_online.set(online);
        }

        // Get or create stable device_id for this client
        let device_id_str = device_id::get_or_create_device_id();
        debug_log!("📱 Device ID: {}", device_id_str);
        let device_id = StoredValue::new(device_id_str);

        // Initialize sequence number
        let sequence_number = RwSignal::new(0i64);

        // Create WebSocket service to handle real-time sync
        // Legacy mutation handler (for backward compatibility)
        let ws = WebSocketService::new(
            {
                let db = db_stored;
                move |mutation| {
                    debug_log!("📥 Applying legacy WebSocket mutation");

                    // Apply mutation to local state
                    items.update(|items| {
                        mutation.apply(items);
                    });

                    // Remove from pending queue (mutation confirmed by server)
                    // Convert legacy ItemMutation to unified Mutation for comparison
                    let unified_mutation = Self::item_mutation_to_unified(&mutation);
                    pending_mutations.update(|pending| {
                        let original_len = pending.len();
                        pending.retain(|m| !Self::mutations_equal(m, &unified_mutation));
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
            },
            {
                // Unified mutation handler (new system)
                let db = db_stored;
                move |mutation| {
                    debug_log!(
                        "📥 Applying unified mutation from WebSocket: {:?}",
                        mutation.mutation_type()
                    );

                    // Apply to lists state
                    lists.update(|lists| {
                        mutation.apply_to_lists(lists);
                    });

                    // Apply to items state
                    items.update(|items| {
                        mutation.apply_to_items(items);
                    });

                    // Persist to IndexedDB based on mutation type
                    db.with_value(|db| {
                        match &mutation {
                            // List mutations - currently lists aren't persisted to IndexedDB
                            // TODO: Add list persistence to IndexedDB
                            Mutation::ListAdd(_)
                            | Mutation::ListUpdateName { .. }
                            | Mutation::ListUpdatePosition { .. }
                            | Mutation::ListDelete(_) => {
                                debug_log!("📝 List mutation (not persisting to IndexedDB yet)");
                            }
                            // Item mutations
                            Mutation::ItemAdd(item) => {
                                db.add(item.clone());
                            }
                            Mutation::ItemUpdateTitle { id, .. }
                            | Mutation::ItemSetComplete { id, .. }
                            | Mutation::ItemUpdatePosition { id, .. } => {
                                if let Some(item) = items.with_untracked(|items| {
                                    items.iter().find(|i| i.id == *id).cloned()
                                }) {
                                    db.update(item);
                                }
                            }
                            Mutation::ItemDelete(id) => {
                                db.delete(*id);
                            }
                        }
                    });

                    // Note: We don't remove from pending_mutations here because
                    // pending queue still uses ItemMutation. When fully migrated,
                    // we'll need to update the pending queue to use Mutation enum.
                }
            },
        );

        // Initialize current_list_id from localStorage or fetch from backend
        let current_list_id = RwSignal::new(Self::get_cached_default_list_id());

        let store = Self {
            items,
            lists,
            db: db_stored,
            sync,
            ws,
            pending_mutations,
            failed_mutations,
            config,
            network_online,
            current_list_id,
            device_id,
            sequence_number,
        };

        // Load lists from IndexedDB first (for instant UI)
        db.load_lists({
            move |loaded_lists| {
                debug_log!("📦 Loaded {} lists from IndexedDB", loaded_lists.len());

                if !loaded_lists.is_empty() {
                    lists.set(loaded_lists.clone());

                    // Set current list to cached default or first list
                    let cached_default = Self::get_cached_default_list_id();
                    if cached_default != Uuid::nil() {
                        current_list_id.set(cached_default);
                    } else if let Some(first_list) = loaded_lists.first() {
                        current_list_id.set(first_list.id);
                    }
                }

                // Then sync with backend if enabled
                if config.enable_server_sync.get_untracked() {
                    use leptos::task::spawn_local;
                    let api_url = crate::app_config::FrontendConfig::get().api_url;

                    spawn_local(async move {
                        debug_log!("🔄 Fetching lists from backend...");

                        // Fetch lists from backend
                        match Self::fetch_lists(api_url).await {
                            Ok(backend_lists) => {
                                debug_log!("📋 Fetched {} lists from backend", backend_lists.len());

                                // Find lists that exist locally but not on backend
                                let local_only_lists: Vec<List> = loaded_lists
                                    .iter()
                                    .filter(|local_list| {
                                        !backend_lists
                                            .iter()
                                            .any(|backend_list| backend_list.id == local_list.id)
                                    })
                                    .cloned()
                                    .collect();

                                if !local_only_lists.is_empty() {
                                    debug_log!(
                                        "📤 Found {} lists that need syncing to backend",
                                        local_only_lists.len()
                                    );

                                    // Sync local-only lists to backend
                                    for list in &local_only_lists {
                                        Self::sync_list_to_backend(api_url, list.clone()).await;
                                    }
                                }

                                // Find default list from backend
                                if let Some(default_list) =
                                    backend_lists.iter().find(|l| l.is_default)
                                {
                                    debug_log!(
                                        "📋 Default list ID from backend: {}",
                                        default_list.id
                                    );
                                    current_list_id.set(default_list.id);
                                    Self::cache_default_list_id(default_list.id);
                                }

                                // Merge: prefer backend lists, add any local-only lists
                                let mut merged_lists = backend_lists.clone();
                                for local_list in &local_only_lists {
                                    if !merged_lists.iter().any(|l| l.id == local_list.id) {
                                        merged_lists.push(local_list.clone());
                                    }
                                }
                                merged_lists
                                    .sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());

                                // Update lists signal with merged data
                                lists.set(merged_lists.clone());

                                // Save merged lists to IndexedDB
                                db_stored.with_value(|db| {
                                    db.save_lists(merged_lists);
                                });
                            }
                            Err(e) => {
                                debug_log!(
                                    "⚠️ Failed to fetch lists from backend: {}. Using local data.",
                                    e
                                );
                            }
                        }
                    });
                }
            }
        });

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

                // After loading from IndexedDB, fetch from server in background and merge
                // This happens asynchronously without blocking the UI
                // Only if sync is enabled
                if sync_enabled.get_untracked() {
                    debug_log!("🔄 Fetching from server (sync enabled)");
                    sync.fetch_all({
                        let items = items;
                        move |result| match result {
                            Ok(server_items) => {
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
                                    local_items.sort_by(|a, b| {
                                        a.position.partial_cmp(&b.position).unwrap()
                                    });

                                    debug_log!(
                                        "Merged server data: {} new items, {} existing items",
                                        added,
                                        updated
                                    );
                                });
                            }
                            Err(e) => {
                                debug_log!(
                                    "⚠️ Failed to fetch items from server: {} (retriable: {})",
                                    e,
                                    e.is_retriable()
                                );
                                // Items from IndexedDB are already loaded, so app still works
                            }
                        }
                    });
                } else {
                    debug_log!("⏸️  Server sync disabled, skipping initial fetch");
                }
            }
        });

        // Load pending mutations from previous session
        db.load_pending_mutations({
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

    /// Apply a unified mutation - LOCAL-FIRST implementation
    /// 1. Apply to local state immediately (UI updates instantly)
    /// 2. Persist to IndexedDB (survives browser reload)
    /// 3. Send to server via WebSocket (optional - works offline)
    ///
    /// This method maintains local-first guarantees:
    /// - UI never blocks on network
    /// - Everything works offline
    /// - IndexedDB is source of truth
    pub fn apply_unified_mutation(&self, mutation: Mutation) {
        debug_log!(
            "🔧 Applying unified mutation: {:?}",
            mutation.mutation_type()
        );

        // STEP 1: Apply to local state IMMEDIATELY (local-first principle)
        // UI updates instantly without waiting for network
        self.lists.update(|lists| {
            mutation.apply_to_lists(lists);
        });
        self.items.update(|items| {
            mutation.apply_to_items(items);
        });

        // STEP 2: Persist to IndexedDB (async, non-blocking)
        // This ensures data survives browser reload
        self.db.with_value(|db| {
            match &mutation {
                // List mutations - TODO: persist lists to IndexedDB
                Mutation::ListAdd(_)
                | Mutation::ListUpdateName { .. }
                | Mutation::ListUpdatePosition { .. }
                | Mutation::ListDelete(_) => {
                    debug_log!("📝 List mutation (not persisting to IndexedDB yet)");
                }
                // Item mutations - persist to IndexedDB
                Mutation::ItemAdd(item) => {
                    debug_log!("💾 Adding to DB: {}", item.title);
                    db.add(item.clone());
                }
                Mutation::ItemUpdateTitle { id, .. }
                | Mutation::ItemSetComplete { id, .. }
                | Mutation::ItemUpdatePosition { id, .. } => {
                    if let Some(item) = self
                        .items
                        .with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                    {
                        debug_log!("📝 Updating in DB: {}", item.title);
                        db.update(item);
                    }
                }
                Mutation::ItemDelete(id) => {
                    debug_log!("🗑️  Deleting from DB: {:?}", id);
                    db.delete(*id);
                }
            }
        });

        // STEP 3: Queue for sync (ALWAYS - whether WS connected or not)
        // This ensures offline mutations are synced via HTTP fallback
        self.pending_mutations.update(|pending| {
            // Deduplicate: remove any existing mutation for the same target
            pending.retain(|m| !Self::mutations_equal(m, &mutation));

            // Add new mutation to queue
            pending.push(mutation.clone());

            debug_log!("📝 Queued mutation (pending: {})", pending.len());

            // Persist queue to IndexedDB (survive browser reload)
            self.db.with_value(|db| {
                db.save_pending_mutations(pending.clone());
            });
        });

        // STEP 4: Send via WebSocket if connected (instant sync)
        // When server confirms, mutation will be removed from queue
        if self.ws.is_connected() {
            // Get current timestamp and sequence number
            let timestamp = shared::current_timestamp_ms();
            let seq = self.sequence_number.get_untracked();

            // Increment sequence number for next mutation
            self.sequence_number.set(seq + 1);

            // Send via WebSocket with metadata
            self.device_id.with_value(|device_id| {
                self.ws
                    .send_mutation(mutation, timestamp, device_id.clone(), seq);
            });

            debug_log!("📤 Sent mutation via WebSocket (seq: {})", seq);
        } else {
            debug_log!(
                "⚠️  WebSocket disconnected - mutation queued for HTTP sync (pending: {})",
                self.pending_mutations.with_untracked(|p| p.len())
            );
        }
    }

    /// Apply a legacy ItemMutation - for backward compatibility
    /// This method maintains the same local-first guarantees as apply_unified_mutation
    /// Internally converts to unified Mutation format for the queue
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

        // Convert ItemMutation to unified Mutation format
        let unified_mutation = Self::item_mutation_to_unified(&mutation);

        // ALWAYS queue mutation (will be removed when server confirms)
        self.pending_mutations.update(|pending| {
            pending.push(unified_mutation);
            debug_log!("📝 Queued mutation (pending: {})", pending.len());
            // Persist queue to survive browser reload
            self.db.with_value(|db| {
                db.save_pending_mutations(pending.clone());
            });
        });

        // Send via WebSocket if connected (legacy - no metadata)
        // This is still supported for backward compatibility
        // but new code should use apply_unified_mutation instead
        debug_log!("⚠️  Using legacy mutation system - consider migrating to unified mutations");
    }

    /// Convert ItemMutation to unified Mutation format
    fn item_mutation_to_unified(mutation: &ItemMutation) -> Mutation {
        match mutation {
            ItemMutation::Add(item) => Mutation::ItemAdd(item.clone()),
            ItemMutation::UpdateTitle { id, title, .. } => Mutation::ItemUpdateTitle {
                id: *id,
                title: title.clone(),
            },
            ItemMutation::SetComplete { id, completed, .. } => Mutation::ItemSetComplete {
                id: *id,
                completed: *completed,
            },
            ItemMutation::UpdatePosition { id, position, .. } => Mutation::ItemUpdatePosition {
                id: *id,
                position: *position,
            },
            ItemMutation::Delete(id) => Mutation::ItemDelete(*id),
        }
    }

    /// Apply mutations from server (don't add to pending)
    fn apply_server_mutations(&self, mutations: Vec<Mutation>) {
        if mutations.is_empty() {
            return;
        }

        debug_log!("🔄 Received {} mutations from server", mutations.len());

        // Separate list and item mutations
        let mut list_mutations = Vec::new();
        let mut item_mutations = Vec::new();

        for mutation in mutations {
            match &mutation {
                Mutation::ListAdd(_)
                | Mutation::ListUpdateName { .. }
                | Mutation::ListUpdatePosition { .. }
                | Mutation::ListDelete(_) => {
                    list_mutations.push(mutation);
                }
                Mutation::ItemAdd(_)
                | Mutation::ItemUpdateTitle { .. }
                | Mutation::ItemSetComplete { .. }
                | Mutation::ItemUpdatePosition { .. }
                | Mutation::ItemDelete(_) => {
                    item_mutations.push(mutation);
                }
            }
        }

        // Apply list mutations first
        for mutation in list_mutations {
            debug_log!("  Applying list mutation: {:?}", mutation);
            self.lists.update(|lists| {
                mutation.apply_to_lists(lists);
            });
        }

        // Group item mutations by item ID to keep only the latest position update per item
        let mut latest_mutations: std::collections::HashMap<Option<uuid::Uuid>, Mutation> =
            std::collections::HashMap::new();

        for mutation in item_mutations {
            match &mutation {
                Mutation::ItemAdd(item) => {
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
                Mutation::ItemUpdatePosition { id, .. } => {
                    // Keep only the latest position update for each item
                    latest_mutations.insert(Some(*id), mutation);
                }
                _ => {
                    latest_mutations.insert(None, mutation);
                }
            }
        }

        debug_log!(
            "  Applying {} unique item mutations",
            latest_mutations.len()
        );

        // Apply the deduplicated item mutations
        for (_key, mutation) in latest_mutations {
            debug_log!("  Applying: {:?}", mutation);

            // Apply to local state (use tracked update to notify UI)
            self.items.update(|items| {
                mutation.apply_to_items(items);
            });

            // Persist to database
            self.db.with_value(|db| match &mutation {
                Mutation::ItemAdd(item) => {
                    db.add(item.clone());
                }
                Mutation::ItemUpdateTitle { id, .. }
                | Mutation::ItemSetComplete { id, .. }
                | Mutation::ItemUpdatePosition { id, .. } => {
                    if let Some(item) = self
                        .items
                        .with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                    {
                        db.update(item);
                    }
                }
                Mutation::ItemDelete(id) => {
                    db.delete(*id);
                }
                _ => {} // List mutations don't persist to items DB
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

        let mut pending = self.pending_mutations.get_untracked();
        if !pending.is_empty() {
            debug_log!("🔄 Immediate sync: {} pending mutations", pending.len());

            // Sort mutations by dependency to ensure lists sync before items
            Self::sort_mutations_by_dependency(&mut pending);
            debug_log!("📋 Sorted mutations by dependency (lists first)");

            let sync = self.sync;
            let store_copy = *self;
            let pending_mutations = self.pending_mutations;
            let failed_mutations = self.failed_mutations;
            let db = self.db;

            sync.sync(pending.clone(), move |result| match result {
                Ok(server_mutations) => {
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
                }
                Err(e) => {
                    debug_log!(
                        "❌ Immediate sync failed: {} (retriable: {})",
                        e,
                        e.is_retriable()
                    );

                    // Classify error and handle accordingly
                    if !e.is_retriable() {
                        // Move to failed mutations queue
                        failed_mutations.update(|failed| {
                            for mutation in &pending {
                                failed.push((mutation.clone(), e.clone()));
                            }
                        });
                        // Clear pending queue since these are now in failed queue
                        pending_mutations.set(Vec::new());
                        db.with_value(|db| {
                            db.clear_pending_mutations();
                        });
                        debug_log!(
                            "⚠️  Moved {} mutations to failed queue (non-retriable)",
                            pending.len()
                        );
                    }
                    // For retriable errors, mutations stay in pending queue and will retry
                }
            });
        }
    }

    fn start_periodic_sync(&self) {
        let sync = self.sync;
        let pending_mutations = self.pending_mutations;
        let failed_mutations = self.failed_mutations;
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
                let mut mutations = pending_mutations.with_untracked(|p| p.clone());

                if !mutations.is_empty() {
                    // Sort mutations by dependency to ensure lists sync before items
                    Self::sort_mutations_by_dependency(&mut mutations);

                    debug_log!(
                        "📤 Syncing {} mutations to server via HTTP (dependency-ordered)",
                        mutations.len()
                    );

                    // Sync with server
                    sync.sync(mutations.clone(), move |result| match result {
                        Ok(server_mutations) => {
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
                        }
                        Err(e) => {
                            debug_log!(
                                "❌ Periodic sync failed: {} (retriable: {})",
                                e,
                                e.is_retriable()
                            );

                            // Classify error and handle accordingly
                            if !e.is_retriable() {
                                // Move to failed mutations queue
                                failed_mutations.update(|failed| {
                                    for mutation in &mutations {
                                        failed.push((mutation.clone(), e.clone()));
                                    }
                                });
                                // Clear pending queue since these are now in failed queue
                                pending_mutations.set(Vec::new());
                                db.with_value(|db| {
                                    db.clear_pending_mutations();
                                });
                                debug_log!(
                                    "⚠️  Moved {} mutations to failed queue (non-retriable)",
                                    mutations.len()
                                );
                            }
                            // For retriable errors, mutations stay in pending queue and will retry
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

    /// Get the failed mutations queue (for displaying errors to user)
    pub fn failed_mutations(&self) -> RwSignal<Vec<(Mutation, SyncError)>> {
        self.failed_mutations
    }

    /// Clear all failed mutations (user acknowledged the errors)
    pub fn clear_failed_mutations(&self) {
        self.failed_mutations.set(Vec::new());
    }

    /// Retry all failed mutations (move them back to pending queue)
    pub fn retry_failed_mutations(&self) {
        self.failed_mutations.update(|failed| {
            self.pending_mutations.update(|pending| {
                for (mutation, _error) in failed.drain(..) {
                    pending.push(mutation);
                }
            });
            // Persist updated pending queue
            self.pending_mutations.with_untracked(|pending| {
                self.db.with_value(|db| {
                    db.save_pending_mutations(pending.clone());
                });
            });
        });
        debug_log!("♻️  Moved failed mutations back to pending queue for retry");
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
        self.sync.fetch_all(move |result| match result {
            Ok(server_items) => {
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
            }
            Err(e) => {
                debug_log!("❌ Sync failed: {} (retriable: {})", e, e.is_retriable());
            }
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
            list_id: self.current_list_id.get(),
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

    /// Public method to update an item's position
    pub fn update_position(&self, item_id: Uuid, position: f64) {
        self.apply_position_update(item_id, position);
    }

    pub fn delete_item(&self, id: Uuid) {
        self.apply_mutation(ItemMutation::Delete(id));
    }

    // List management methods

    /// Get all lists
    pub fn get_lists(&self) -> Vec<List> {
        self.lists.get()
    }

    /// Get the current list ID
    pub fn get_current_list_id(&self) -> Uuid {
        self.current_list_id.get()
    }

    /// Switch to a different list
    pub fn switch_list(&self, list_id: Uuid) {
        self.current_list_id.set(list_id);
        // Also cache it for next reload
        Self::cache_default_list_id(list_id);
    }

    /// Get items for the current list
    pub fn get_current_list_items(&self) -> Vec<Item> {
        let current_id = self.current_list_id.get();
        self.items.with(|items| {
            items
                .iter()
                .filter(|item| item.list_id == current_id)
                .cloned()
                .collect()
        })
    }

    /// Create a new list
    pub fn create_list(&self, name: String) {
        // Calculate next position
        let next_position = self
            .lists
            .with(|lists| lists.iter().map(|l| l.position).fold(0.0, f64::max) + 1.0);

        let list = List::new(name, next_position, false);
        let list_id = list.id;

        // Apply mutation locally (optimistic update)
        self.lists.update(|lists| {
            lists.push(list.clone());
            lists.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap());
        });

        // Save to IndexedDB for offline persistence
        self.lists.with_untracked(|lists| {
            self.db.with_value(|db| {
                db.save_lists(lists.clone());
            });
        });

        debug_log!("Created list: {} (id: {})", list.name, list_id);

        // Add to mutation queue for syncing (NEW: unified approach)
        // This ensures lists sync before items via dependency ordering
        self.pending_mutations.update(|pending| {
            pending.push(Mutation::ListAdd(list.clone()));
            debug_log!("📝 Queued ListAdd mutation (pending: {})", pending.len());

            // Persist queue to survive browser reload
            self.db.with_value(|db| {
                db.save_pending_mutations(pending.clone());
            });
        });

        debug_log!("📋 List will sync via mutation queue (dependency-ordered)");
    }

    /// Delete a list (cannot delete default list)
    pub fn delete_list(&self, list_id: Uuid) {
        // Check if it's the default list
        let is_default = self.lists.with(|lists| {
            lists
                .iter()
                .find(|l| l.id == list_id)
                .map(|l| l.is_default)
                .unwrap_or(false)
        });

        if is_default {
            debug_log!("⚠️  Cannot delete default list");
            return;
        }

        // Apply mutation locally - delete list
        self.lists.update(|lists| {
            lists.retain(|l| l.id != list_id);
        });

        // Save updated lists to IndexedDB
        self.lists.with_untracked(|lists| {
            self.db.with_value(|db| {
                db.save_lists(lists.clone());
            });
        });

        // Also delete all items in this list (cascade)
        self.items.update(|items| {
            items.retain(|i| i.list_id != list_id);
        });

        // Clean up ALL pending mutations that reference this deleted list
        // This prevents foreign key errors when syncing after offline list deletion
        let original_len = self
            .pending_mutations
            .with_untracked(|mutations| mutations.len());

        // Get snapshot of current items to check list_id for update/delete mutations
        let items_snapshot = self.items.get_untracked();

        self.pending_mutations.update(|mutations| {
            mutations.retain(|mutation| {
                match mutation {
                    // Remove list mutations for this list
                    Mutation::ListAdd(list) => list.id != list_id,
                    Mutation::ListUpdateName { id, .. } => *id != list_id,
                    Mutation::ListUpdatePosition { id, .. } => *id != list_id,
                    Mutation::ListDelete(id) => *id != list_id,

                    // For item Add mutations, check the item's list_id directly
                    Mutation::ItemAdd(item) => item.list_id != list_id,

                    // For item update mutations, find the item and check its list_id
                    Mutation::ItemUpdateTitle { id, .. }
                    | Mutation::ItemSetComplete { id, .. }
                    | Mutation::ItemUpdatePosition { id, .. } => {
                        items_snapshot
                            .iter()
                            .find(|item| item.id == *id)
                            .map(|item| item.list_id != list_id)
                            .unwrap_or(true) // Keep mutation if item not found (might be for different list)
                    }

                    // For delete mutations, we can't determine the list_id
                    // Conservative approach: keep them (backend will handle gracefully)
                    Mutation::ItemDelete(_) => true,
                }
            });
        });

        let cleaned_count = original_len
            - self
                .pending_mutations
                .with_untracked(|mutations| mutations.len());

        if cleaned_count > 0 {
            debug_log!(
                "🗑️  Cleaned up {} orphaned pending mutations for deleted list",
                cleaned_count
            );
            // Persist cleaned mutations
            self.pending_mutations.with_untracked(|mutations| {
                self.db.with_value(|db| {
                    db.save_pending_mutations(mutations.clone());
                });
            });
        }

        // If we were viewing this list, switch to default
        if self.current_list_id.get() == list_id
            && let Some(default_list) = self
                .lists
                .with(|lists| lists.iter().find(|l| l.is_default).map(|l| l.id))
        {
            self.current_list_id.set(default_list);
        }

        // Add ListDelete mutation to queue for syncing
        self.pending_mutations.update(|pending| {
            pending.push(Mutation::ListDelete(list_id));
            debug_log!("📝 Queued ListDelete mutation (pending: {})", pending.len());

            // Persist queue to survive browser reload
            self.db.with_value(|db| {
                db.save_pending_mutations(pending.clone());
            });
        });

        debug_log!("Deleted list: {}", list_id);
    }

    /// Sort mutations by dependency to ensure lists are synced before items
    /// This prevents foreign key errors when syncing list+item operations together
    fn sort_mutations_by_dependency(mutations: &mut [Mutation]) {
        mutations.sort_by_key(|m| match m {
            // Priority 0: List additions (must come first - creates the list)
            Mutation::ListAdd(_) => (0, 0),

            // Priority 1: List updates (after list exists)
            Mutation::ListUpdateName { .. } => (1, 0),
            Mutation::ListUpdatePosition { .. } => (1, 1),

            // Priority 2: Item additions (after list exists)
            Mutation::ItemAdd(_) => (2, 0),

            // Priority 3: Item updates (after items exist)
            Mutation::ItemUpdateTitle { .. } => (3, 0),
            Mutation::ItemSetComplete { .. } => (3, 1),
            Mutation::ItemUpdatePosition { .. } => (3, 2),

            // Priority 4: Deletions (last - cleanup operations)
            Mutation::ItemDelete(_) => (4, 0),
            Mutation::ListDelete(_) => (4, 1), // List deletes last (CASCADE will handle items)
        });
    }

    /// Compare two mutations for equality (used for deduplication)
    fn mutations_equal(a: &Mutation, b: &Mutation) -> bool {
        use Mutation::*;
        match (a, b) {
            // List mutations
            (ListAdd(list_a), ListAdd(list_b)) => list_a.id == list_b.id,
            (ListUpdateName { id: id_a, .. }, ListUpdateName { id: id_b, .. }) => id_a == id_b,
            (ListUpdatePosition { id: id_a, .. }, ListUpdatePosition { id: id_b, .. }) => {
                id_a == id_b
            }
            (ListDelete(id_a), ListDelete(id_b)) => id_a == id_b,

            // Item mutations
            (ItemAdd(item_a), ItemAdd(item_b)) => item_a.id == item_b.id,
            (ItemUpdateTitle { id: id_a, .. }, ItemUpdateTitle { id: id_b, .. }) => id_a == id_b,
            (ItemSetComplete { id: id_a, .. }, ItemSetComplete { id: id_b, .. }) => id_a == id_b,
            (ItemUpdatePosition { id: id_a, .. }, ItemUpdatePosition { id: id_b, .. }) => {
                id_a == id_b
            }
            (ItemDelete(id_a), ItemDelete(id_b)) => id_a == id_b,

            // Different types are not equal
            _ => false,
        }
    }

    /// Fetch all lists from the backend
    async fn fetch_lists(api_url: &str) -> Result<Vec<List>, String> {
        use gloo_net::http::Request;

        let url = format!("{}/api/lists", api_url);
        let response = Request::get(&url)
            .send()
            .await
            .map_err(|e| format!("Failed to fetch lists: {}", e))?;

        response
            .json()
            .await
            .map_err(|e| format!("Failed to parse lists: {}", e))
    }

    /// Sync a list to the backend
    async fn sync_list_to_backend(api_url: &str, list: List) {
        use gloo_net::http::Request;
        use serde::Serialize;

        #[derive(Serialize)]
        struct CreateListRequest {
            id: Uuid,
            name: String,
            position: f64,
            is_default: bool,
        }

        let request_body = CreateListRequest {
            id: list.id,
            name: list.name.clone(),
            position: list.position,
            is_default: list.is_default,
        };

        let url = format!("{}/api/lists", api_url);
        debug_log!("📤 Syncing list to backend: {} ({})", list.name, list.id);

        match Request::post(&url).json(&request_body) {
            Ok(request) => match request.send().await {
                Ok(response) => {
                    if response.ok() {
                        debug_log!("✅ List synced to backend: {} ({})", list.name, list.id);
                    } else {
                        debug_log!(
                            "⚠️ Backend returned error syncing list: {} - {}",
                            response.status(),
                            response.status_text()
                        );
                    }
                }
                Err(e) => {
                    debug_log!("⚠️ Failed to sync list to backend: {}", e);
                }
            },
            Err(e) => {
                debug_log!("⚠️ Failed to create sync request: {}", e);
            }
        }
    }

    /// Cache the default list ID in localStorage
    fn cache_default_list_id(list_id: Uuid) {
        if let Some(window) = web_sys::window()
            && let Ok(Some(storage)) = window.local_storage()
        {
            let _ = storage.set_item("default_list_id", &list_id.to_string());
        }
    }

    /// Get the cached default list ID from localStorage, or return nil UUID if not found
    fn get_cached_default_list_id() -> Uuid {
        if let Some(window) = web_sys::window()
            && let Ok(Some(storage)) = window.local_storage()
            && let Ok(Some(id_str)) = storage.get_item("default_list_id")
            && let Ok(uuid) = Uuid::parse_str(&id_str)
        {
            debug_log!("📋 Using cached default list ID: {}", uuid);
            return uuid;
        }
        debug_log!("⚠️  No cached default list ID, using nil (will fetch from backend)");
        Uuid::nil()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::{Item, List, Mutation};
    use uuid::Uuid;

    #[test]
    fn test_sort_mutations_by_dependency() {
        let list_id = Uuid::new_v4();
        let item1_id = Uuid::new_v4();
        let item2_id = Uuid::new_v4();

        // Create mutations in random order (worst case: items before lists)
        let mut mutations = vec![
            // Items first (should be moved after list)
            Mutation::ItemAdd(Item {
                id: item1_id,
                list_id,
                title: "Item 1".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 100,
            }),
            Mutation::ItemSetComplete {
                id: item1_id,
                completed: true,
            },
            // List deletion (should be last)
            Mutation::ListDelete(list_id),
            // Item updates (should be middle)
            Mutation::ItemUpdateTitle {
                id: item2_id,
                title: "Updated".to_string(),
            },
            // List creation (should be first!)
            Mutation::ListAdd(List {
                id: list_id,
                name: "Test List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: 1.0,
                is_default: false,
            }),
            // More item operations
            Mutation::ItemAdd(Item {
                id: item2_id,
                list_id,
                title: "Item 2".to_string(),
                completed: false,
                position: 2.0,
                updated_at: 100,
            }),
            // List updates (should be after list add, before items)
            Mutation::ListUpdateName {
                id: list_id,
                name: "Updated List".to_string(),
            },
            Mutation::ListUpdatePosition {
                id: list_id,
                position: 5.0,
            },
            // Item deletion (should be before list deletion)
            Mutation::ItemDelete(item1_id),
        ];

        // Sort the mutations
        ItemStore::sort_mutations_by_dependency(&mut mutations);

        // Verify correct order
        let types: Vec<_> = mutations.iter().map(|m| m.mutation_type()).collect();

        // Expected order:
        // 1. ListAdd (priority 0)
        // 2. ListUpdateName (priority 1.0)
        // 3. ListUpdatePosition (priority 1.1)
        // 4. ItemAdd x2 (priority 2)
        // 5. ItemUpdateTitle (priority 3.0)
        // 6. ItemSetComplete (priority 3.1)
        // 7. ItemDelete (priority 4.0)
        // 8. ListDelete (priority 4.1)

        assert_eq!(types[0], "ListAdd", "ListAdd should be first");
        assert_eq!(
            types[1], "ListUpdateName",
            "ListUpdateName should be second"
        );
        assert_eq!(
            types[2], "ListUpdatePosition",
            "ListUpdatePosition should be third"
        );

        // ItemAdd mutations (order among same priority is preserved)
        assert!(
            types[3] == "ItemAdd" && types[4] == "ItemAdd",
            "ItemAdd mutations should come after list operations"
        );

        assert_eq!(
            types[5], "ItemUpdateTitle",
            "ItemUpdateTitle should come after ItemAdd"
        );
        assert_eq!(
            types[6], "ItemSetComplete",
            "ItemSetComplete should come after updates"
        );
        assert_eq!(
            types[7], "ItemDelete",
            "ItemDelete should come before ListDelete"
        );
        assert_eq!(types[8], "ListDelete", "ListDelete should be last");
    }

    #[test]
    fn test_sort_mutations_minimal_case() {
        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();

        // Simplest case: item before list (classic foreign key error scenario)
        let mut mutations = vec![
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Item".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 100,
            }),
            Mutation::ListAdd(List {
                id: list_id,
                name: "List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: 1.0,
                is_default: false,
            }),
        ];

        ItemStore::sort_mutations_by_dependency(&mut mutations);

        assert_eq!(
            mutations[0].mutation_type(),
            "ListAdd",
            "List must come before items that reference it"
        );
        assert_eq!(
            mutations[1].mutation_type(),
            "ItemAdd",
            "Item must come after its list"
        );
    }

    #[test]
    fn test_sort_mutations_empty() {
        let mut mutations: Vec<Mutation> = vec![];
        ItemStore::sort_mutations_by_dependency(&mut mutations);
        assert_eq!(mutations.len(), 0, "Empty mutations should remain empty");
    }

    #[test]
    fn test_sort_mutations_single() {
        let mut mutations = vec![Mutation::ListAdd(List {
            id: Uuid::new_v4(),
            name: "List".to_string(),
            created_at: 100,
            updated_at: 100,
            position: 1.0,
            is_default: false,
        })];

        ItemStore::sort_mutations_by_dependency(&mut mutations);
        assert_eq!(mutations.len(), 1, "Single mutation should remain");
    }

    #[test]
    fn test_sort_mutations_preserves_stability() {
        let list_id = Uuid::new_v4();
        let item1_id = Uuid::new_v4();
        let item2_id = Uuid::new_v4();
        let item3_id = Uuid::new_v4();

        // Multiple items with same priority - order should be preserved
        let mut mutations = vec![
            Mutation::ListAdd(List {
                id: list_id,
                name: "List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: 1.0,
                is_default: false,
            }),
            Mutation::ItemAdd(Item {
                id: item1_id,
                list_id,
                title: "Item 1".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 100,
            }),
            Mutation::ItemAdd(Item {
                id: item2_id,
                list_id,
                title: "Item 2".to_string(),
                completed: false,
                position: 2.0,
                updated_at: 100,
            }),
            Mutation::ItemAdd(Item {
                id: item3_id,
                list_id,
                title: "Item 3".to_string(),
                completed: false,
                position: 3.0,
                updated_at: 100,
            }),
        ];

        ItemStore::sort_mutations_by_dependency(&mut mutations);

        // Verify list is first
        assert_eq!(mutations[0].mutation_type(), "ListAdd");

        // Verify items maintain their original order (stable sort)
        match (&mutations[1], &mutations[2], &mutations[3]) {
            (Mutation::ItemAdd(i1), Mutation::ItemAdd(i2), Mutation::ItemAdd(i3)) => {
                assert_eq!(i1.id, item1_id);
                assert_eq!(i2.id, item2_id);
                assert_eq!(i3.id, item3_id);
            }
            _ => panic!("Expected three ItemAdd mutations in order"),
        }
    }

    #[test]
    fn test_mutations_equal_same_item_add() {
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let mutation1 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(), // Same item, even with same data
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        assert!(
            ItemStore::mutations_equal(&mutation1, &mutation2),
            "Two ItemAdd mutations with same ID should be equal"
        );
    }

    #[test]
    fn test_mutations_equal_different_item_ids() {
        let item1_id = Uuid::new_v4();
        let item2_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let mutation1 = Mutation::ItemAdd(Item {
            id: item1_id,
            list_id,
            title: "Item 1".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item2_id,
            list_id,
            title: "Item 2".to_string(),
            completed: false,
            position: 2.0,
            updated_at: 100,
        });

        assert!(
            !ItemStore::mutations_equal(&mutation1, &mutation2),
            "ItemAdd mutations with different IDs should not be equal"
        );
    }

    #[test]
    fn test_mutations_equal_same_update_title() {
        let item_id = Uuid::new_v4();

        let mutation1 = Mutation::ItemUpdateTitle {
            id: item_id,
            title: "Title 1".to_string(),
        };

        let mutation2 = Mutation::ItemUpdateTitle {
            id: item_id,
            title: "Title 2".to_string(), // Different title, but same target ID
        };

        assert!(
            ItemStore::mutations_equal(&mutation1, &mutation2),
            "Two UpdateTitle mutations for same item should be equal (dedup logic)"
        );
    }

    #[test]
    fn test_mutations_equal_different_mutation_types() {
        let item_id = Uuid::new_v4();

        let mutation1 = Mutation::ItemUpdateTitle {
            id: item_id,
            title: "Title".to_string(),
        };

        let mutation2 = Mutation::ItemSetComplete {
            id: item_id,
            completed: true,
        };

        assert!(
            !ItemStore::mutations_equal(&mutation1, &mutation2),
            "Different mutation types should not be equal"
        );
    }

    #[test]
    fn test_mutations_equal_list_mutations() {
        let list_id = Uuid::new_v4();

        let mutation1 = Mutation::ListUpdateName {
            id: list_id,
            name: "Name 1".to_string(),
        };

        let mutation2 = Mutation::ListUpdateName {
            id: list_id,
            name: "Name 2".to_string(),
        };

        assert!(
            ItemStore::mutations_equal(&mutation1, &mutation2),
            "ListUpdateName mutations for same list should be equal"
        );
    }

    #[test]
    fn test_mutations_equal_delete_mutations() {
        let item_id = Uuid::new_v4();

        let mutation1 = Mutation::ItemDelete(item_id);
        let mutation2 = Mutation::ItemDelete(item_id);

        assert!(
            ItemStore::mutations_equal(&mutation1, &mutation2),
            "Delete mutations for same item should be equal"
        );
    }

    #[test]
    fn test_deduplication_in_pending_queue() {
        // Simulate the deduplication logic used in apply_unified_mutation
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let mut pending = vec![
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Original".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 100,
            }),
        ];

        // New mutation for same item (should replace the old one)
        let new_mutation = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Updated".to_string(),
            completed: true,
            position: 2.0,
            updated_at: 200,
        });

        // Simulate deduplication logic
        pending.retain(|m| !ItemStore::mutations_equal(m, &new_mutation));
        pending.push(new_mutation.clone());

        assert_eq!(pending.len(), 1, "Should only have one mutation after dedup");

        // Verify the new mutation replaced the old one
        match &pending[0] {
            Mutation::ItemAdd(item) => {
                assert_eq!(item.title, "Updated");
                assert_eq!(item.completed, true);
                assert_eq!(item.position, 2.0);
            }
            _ => panic!("Expected ItemAdd mutation"),
        }
    }

    #[test]
    fn test_deduplication_multiple_updates() {
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let mut pending = vec![
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Item".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 100,
            }),
            Mutation::ItemUpdateTitle {
                id: item_id,
                title: "Title 1".to_string(),
            },
            Mutation::ItemSetComplete {
                id: item_id,
                completed: true,
            },
        ];

        // Add another title update (should dedupe the previous one)
        let new_mutation = Mutation::ItemUpdateTitle {
            id: item_id,
            title: "Title 2".to_string(),
        };

        pending.retain(|m| !ItemStore::mutations_equal(m, &new_mutation));
        pending.push(new_mutation.clone());

        assert_eq!(
            pending.len(),
            3,
            "Should have ItemAdd, ItemSetComplete, and new ItemUpdateTitle"
        );

        // Verify title update was replaced
        let title_updates: Vec<_> = pending
            .iter()
            .filter(|m| matches!(m, Mutation::ItemUpdateTitle { .. }))
            .collect();

        assert_eq!(title_updates.len(), 1, "Should only have one title update");

        match title_updates[0] {
            Mutation::ItemUpdateTitle { title, .. } => {
                assert_eq!(title, "Title 2");
            }
            _ => panic!("Expected ItemUpdateTitle"),
        }
    }

    #[test]
    fn test_item_mutation_to_unified_conversion() {
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        // Test Add conversion
        let legacy_add = ItemMutation::Add(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        let unified_add = ItemStore::item_mutation_to_unified(&legacy_add);
        match unified_add {
            Mutation::ItemAdd(item) => {
                assert_eq!(item.id, item_id);
                assert_eq!(item.title, "Item");
            }
            _ => panic!("Expected Mutation::ItemAdd"),
        }

        // Test UpdateTitle conversion
        let legacy_update = ItemMutation::UpdateTitle {
            id: item_id,
            title: "New Title".to_string(),
            updated_at: 200,
        };

        let unified_update = ItemStore::item_mutation_to_unified(&legacy_update);
        match unified_update {
            Mutation::ItemUpdateTitle { id, title } => {
                assert_eq!(id, item_id);
                assert_eq!(title, "New Title");
            }
            _ => panic!("Expected Mutation::ItemUpdateTitle"),
        }

        // Test SetComplete conversion
        let legacy_complete = ItemMutation::SetComplete {
            id: item_id,
            completed: true,
            updated_at: 300,
        };

        let unified_complete = ItemStore::item_mutation_to_unified(&legacy_complete);
        match unified_complete {
            Mutation::ItemSetComplete { id, completed } => {
                assert_eq!(id, item_id);
                assert_eq!(completed, true);
            }
            _ => panic!("Expected Mutation::ItemSetComplete"),
        }

        // Test UpdatePosition conversion
        let legacy_position = ItemMutation::UpdatePosition {
            id: item_id,
            position: 5.0,
            updated_at: 400,
        };

        let unified_position = ItemStore::item_mutation_to_unified(&legacy_position);
        match unified_position {
            Mutation::ItemUpdatePosition { id, position } => {
                assert_eq!(id, item_id);
                assert_eq!(position, 5.0);
            }
            _ => panic!("Expected Mutation::ItemUpdatePosition"),
        }

        // Test Delete conversion
        let legacy_delete = ItemMutation::Delete(item_id);

        let unified_delete = ItemStore::item_mutation_to_unified(&legacy_delete);
        match unified_delete {
            Mutation::ItemDelete(id) => {
                assert_eq!(id, item_id);
            }
            _ => panic!("Expected Mutation::ItemDelete"),
        }
    }

    #[test]
    fn test_offline_sync_scenario_simulation() {
        // Simulate the flow when WebSocket is disconnected:
        // 1. User adds item
        // 2. Mutation is queued
        // 3. User adds another item
        // 4. Both mutations in queue
        // 5. Deduplication prevents issues

        let list_id = Uuid::new_v4();
        let item1_id = Uuid::new_v4();
        let item2_id = Uuid::new_v4();

        let mut pending: Vec<Mutation> = Vec::new();

        // Step 1: Add first item
        let mutation1 = Mutation::ItemAdd(Item {
            id: item1_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        pending.retain(|m| !ItemStore::mutations_equal(m, &mutation1));
        pending.push(mutation1.clone());

        assert_eq!(pending.len(), 1, "Should have 1 mutation after first add");

        // Step 2: Add second item
        let mutation2 = Mutation::ItemAdd(Item {
            id: item2_id,
            list_id,
            title: "Bread".to_string(),
            completed: false,
            position: 2.0,
            updated_at: 101,
        });

        pending.retain(|m| !ItemStore::mutations_equal(m, &mutation2));
        pending.push(mutation2.clone());

        assert_eq!(pending.len(), 2, "Should have 2 mutations after second add");

        // Step 3: Update first item title
        let mutation3 = Mutation::ItemUpdateTitle {
            id: item1_id,
            title: "Milk (2L)".to_string(),
        };

        pending.retain(|m| !ItemStore::mutations_equal(m, &mutation3));
        pending.push(mutation3.clone());

        assert_eq!(
            pending.len(),
            3,
            "Should have 3 mutations (2 adds + 1 update)"
        );

        // Step 4: Update first item title again (should dedupe previous update)
        let mutation4 = Mutation::ItemUpdateTitle {
            id: item1_id,
            title: "Milk (Organic 2L)".to_string(),
        };

        pending.retain(|m| !ItemStore::mutations_equal(m, &mutation4));
        pending.push(mutation4.clone());

        assert_eq!(
            pending.len(),
            3,
            "Should still have 3 mutations (deduped the previous title update)"
        );

        // Verify the latest title update is in the queue
        let title_updates: Vec<_> = pending
            .iter()
            .filter_map(|m| match m {
                Mutation::ItemUpdateTitle { id, title } if *id == item1_id => Some(title.clone()),
                _ => None,
            })
            .collect();

        assert_eq!(title_updates.len(), 1);
        assert_eq!(title_updates[0], "Milk (Organic 2L)");

        // Step 5: Sort by dependency before sending to backend
        ItemStore::sort_mutations_by_dependency(&mut pending);

        // Verify ItemAdd mutations come before ItemUpdateTitle
        let types: Vec<_> = pending.iter().map(|m| m.mutation_type()).collect();
        let add_count = types.iter().filter(|t| **t == "ItemAdd").count();
        let update_count = types.iter().filter(|t| **t == "ItemUpdateTitle").count();

        assert_eq!(add_count, 2);
        assert_eq!(update_count, 1);

        // Verify all ItemAdd mutations come before ItemUpdateTitle
        let first_update_index = types.iter().position(|t| *t == "ItemUpdateTitle").unwrap();
        assert!(
            first_update_index >= 2,
            "ItemUpdateTitle should come after both ItemAdd mutations"
        );
    }
}

#[cfg(all(test, target_arch = "wasm32"))]
mod wasm_tests {
    use super::*;
    use wasm_bindgen_test::*;

    wasm_bindgen_test_configure!(run_in_browser);

    // Note: Full integration tests would require mocking DbService and WebSocketService
    // These tests verify the core logic that doesn't depend on external services

    #[wasm_bindgen_test]
    fn test_mutations_equal_wasm() {
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let mutation1 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item Modified".to_string(),
            completed: true,
            position: 2.0,
            updated_at: 200,
        });

        assert!(
            ItemStore::mutations_equal(&mutation1, &mutation2),
            "Mutations with same item ID should be equal for deduplication"
        );
    }

    #[wasm_bindgen_test]
    fn test_sort_mutations_by_dependency_wasm() {
        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();

        let mut mutations = vec![
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Item".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 100,
            }),
            Mutation::ListAdd(List {
                id: list_id,
                name: "List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: 1.0,
                is_default: false,
            }),
        ];

        ItemStore::sort_mutations_by_dependency(&mut mutations);

        assert_eq!(
            mutations[0].mutation_type(),
            "ListAdd",
            "ListAdd must come before ItemAdd"
        );
        assert_eq!(
            mutations[1].mutation_type(),
            "ItemAdd",
            "ItemAdd must come after its list"
        );
    }

    #[wasm_bindgen_test]
    fn test_deduplication_logic_wasm() {
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let mut pending = vec![
            Mutation::ItemUpdateTitle {
                id: item_id,
                title: "Old Title".to_string(),
            },
        ];

        let new_mutation = Mutation::ItemUpdateTitle {
            id: item_id,
            title: "New Title".to_string(),
        };

        // Simulate the deduplication logic from apply_unified_mutation
        pending.retain(|m| !ItemStore::mutations_equal(m, &new_mutation));
        pending.push(new_mutation);

        assert_eq!(pending.len(), 1, "Should have deduplicated");

        match &pending[0] {
            Mutation::ItemUpdateTitle { title, .. } => {
                assert_eq!(title, "New Title", "Should have the new title");
            }
            _ => panic!("Expected ItemUpdateTitle"),
        }
    }
}
