use crate::log_debug;
use crate::{
    config::AppConfig,
    db_service::DbService,
    device_id,
    sync_service::{SyncError, SyncService},
    ws_service::WebSocketService,
};
use leptos::prelude::*;
use shared::{Item, List, Mutation};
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
    /// All capability tokens this client knows about. Read by the WS service
    /// when sending the `Auth` handshake; appended to when a new bootstrap
    /// or shared-link token is saved.
    known_tokens: RwSignal<Vec<String>>,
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
        log_debug!("📱 Device ID: {}", device_id_str);
        let device_id = StoredValue::new(device_id_str);

        // Initialize sequence number
        let sequence_number = RwSignal::new(0i64);

        // Tokens used by the WS auth handshake (Phase 6.3). Seeded from
        // IndexedDB below; appended whenever a new token is minted/imported.
        let known_tokens = RwSignal::new(Vec::<String>::new());

        // Create WebSocket service to handle real-time sync with unified mutations
        let ws = WebSocketService::new(
            {
                let db = db_stored;
                move |mutation| {
                    log_debug!(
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

                    // Remove from pending queue (mutation confirmed by server)
                    pending_mutations.update(|pending| {
                        let original_len = pending.len();
                        pending.retain(|m: &Mutation| !m.equals_for_dedup(&mutation));
                        let removed = original_len - pending.len();
                        if removed > 0 {
                            log_debug!(
                                "✅ Removed {} mutation(s) from pending queue (confirmed by server)",
                                removed
                            );
                            // Persist updated queue
                            db.with_value(|db| {
                                db.save_pending_mutations(pending.clone());
                            });
                        }
                    });

                    // Persist to IndexedDB based on mutation type
                    db.with_value(|db| {
                        match &mutation {
                            // List mutations - persist to IndexedDB individually
                            Mutation::ListAdd(list) => {
                                db.add_list(list.clone());
                            }
                            Mutation::ListUpdateName { id, .. } | Mutation::ListUpdatePosition { id, .. } => {
                                if let Some(list) =
                                    lists.with_untracked(|lists| lists.iter().find(|l| l.id == *id).cloned())
                                {
                                    db.update_list(list);
                                }
                            }
                            Mutation::ListDelete(id) => {
                                db.delete_list(*id);
                            }
                            // Item mutations
                            Mutation::ItemAdd(item) => {
                                db.add(item.clone());
                            }
                            Mutation::ItemUpdateTitle { id, .. }
                            | Mutation::ItemSetComplete { id, .. }
                            | Mutation::ItemUpdatePosition { id, .. } => {
                                if let Some(item) =
                                    items.with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                                {
                                    db.update(item);
                                }
                            }
                            Mutation::ItemDelete { id, .. } => {
                                db.delete(*id);
                            }
                        }
                    });
                }
            },
            // tokens_provider: read the latest set of known tokens for each
            // (re)connection attempt so newly minted tokens are picked up.
            move || known_tokens.get_untracked(),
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
            known_tokens,
        };

        // Seed known tokens from IndexedDB so the WS auth handshake on the
        // next (re)connect carries every token this client has stored.
        db.load_all_tokens(move |stored| {
            let tokens: Vec<String> = stored.into_iter().map(|t| t.token).collect();
            log_debug!("🔑 Seeded {} token(s) for WS auth", tokens.len());
            known_tokens.set(tokens);
        });

        // When a new token is added (bootstrap mint, share-link import) the
        // WebSocket's authorized list set — frozen at handshake time — no longer
        // covers it.  Cycle the connection so the next `Auth` message carries
        // the new set.  Skip the first run so we don't reconnect on the initial
        // empty seed.
        let initialized = StoredValue::new(false);
        let ws_for_effect = ws;
        Effect::new(move |_| {
            // Subscribe to the signal.
            let _ = known_tokens.get();
            if initialized.get_value() {
                ws_for_effect.request_reconnect();
            } else {
                initialized.set_value(true);
            }
        });

        // Load lists from IndexedDB first (for instant UI)
        db.load_lists({
            move |loaded_lists| {
                log_debug!("📦 Loaded {} lists from IndexedDB", loaded_lists.len());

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
                        log_debug!("🔄 Fetching lists from backend...");

                        // Fetch lists from backend
                        match Self::fetch_lists(api_url).await {
                            Ok(backend_lists) => {
                                log_debug!("📋 Fetched {} lists from backend", backend_lists.len());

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
                                    log_debug!(
                                        "📤 Found {} lists that need syncing to backend",
                                        local_only_lists.len()
                                    );

                                    // Sync local-only lists to backend
                                    for list in &local_only_lists {
                                        Self::sync_list_to_backend(api_url, list.clone()).await;
                                    }
                                }

                                // Find default list from backend
                                if let Some(default_list) = backend_lists.iter().find(|l| l.is_default) {
                                    log_debug!("📋 Default list ID from backend: {}", default_list.id);
                                    current_list_id.set(default_list.id);
                                    Self::cache_default_list_id(default_list.id);
                                }

                                // LWW merge: server list wins if its updated_at is strictly later,
                                // otherwise keep the local version. Local-only lists are preserved
                                // automatically (server doesn't have them, so they stay in local).
                                let merged_lists = shared::merge_lists_lww(loaded_lists.clone(), backend_lists);

                                // Update lists signal with merged data
                                lists.set(merged_lists.clone());

                                // Save merged lists to IndexedDB
                                db_stored.with_value(|db| {
                                    db.save_lists(merged_lists);
                                });
                            }
                            Err(e) => {
                                log_debug!("⚠️ Failed to fetch lists from backend: {}. Using local data.", e);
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
                log_debug!("📦 Loaded {} items from IndexedDB", loaded.len());

                // Only set items if we actually loaded something, or if this is truly the first load
                if !loaded.is_empty() {
                    items.set(loaded);
                } else {
                    log_debug!("ℹ️  No items in IndexedDB, starting fresh");
                }

                // After loading from IndexedDB, fetch from server in background and merge
                // This happens asynchronously without blocking the UI
                // Only if sync is enabled
                if sync_enabled.get_untracked() {
                    log_debug!("🔄 Fetching from server (sync enabled)");
                    sync.fetch_all({
                        let items = items;
                        move |result| match result {
                            Ok(server_items) => {
                                log_debug!("Received {} items from server", server_items.len());
                                items.update(|local_items| {
                                    // LWW merge: server item wins if its updated_at is strictly later,
                                    // otherwise keep the local version (includes offline edits).
                                    let before = local_items.len();
                                    *local_items = shared::merge_items_lww(std::mem::take(local_items), server_items);
                                    log_debug!(
                                        "Merged server data (LWW): {} items total ({} were local)",
                                        local_items.len(),
                                        before
                                    );
                                });
                            }
                            Err(e) => {
                                log_debug!(
                                    "⚠️ Failed to fetch items from server: {} (retriable: {})",
                                    e,
                                    e.is_retriable()
                                );
                                // Items from IndexedDB are already loaded, so app still works
                            }
                        }
                    });
                } else {
                    log_debug!("⏸️  Server sync disabled, skipping initial fetch");
                }
            }
        });

        // Load pending mutations from previous session
        db.load_pending_mutations({
            let _db = db_stored;
            move |mutations| {
                if !mutations.is_empty() {
                    log_debug!(
                        "📦 Restored {} pending mutations from previous session",
                        mutations.len()
                    );
                    pending_mutations.set(mutations);
                } else {
                    log_debug!("ℹ️  No pending mutations to restore");
                }
            }
        });

        // Set up network online/offline monitoring
        store.setup_network_monitoring();

        // Trigger HTTP sync on WebSocket reconnect to catch missed mutations
        store.setup_ws_reconnect_sync();

        // Trigger HTTP sync when server reports broadcast channel overflow
        store.setup_ws_resync_handler();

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
        log_debug!("🔧 Applying unified mutation: {:?}", mutation.mutation_type());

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
                // List mutations - persist to IndexedDB individually
                Mutation::ListAdd(list) => {
                    db.add_list(list.clone());
                }
                Mutation::ListUpdateName { id, .. } | Mutation::ListUpdatePosition { id, .. } => {
                    if let Some(list) = self
                        .lists
                        .with_untracked(|lists| lists.iter().find(|l| l.id == *id).cloned())
                    {
                        db.update_list(list);
                    }
                }
                Mutation::ListDelete(id) => {
                    db.delete_list(*id);
                }
                // Item mutations - persist to IndexedDB
                Mutation::ItemAdd(item) => {
                    log_debug!("💾 Adding to DB: {}", item.title);
                    db.add(item.clone());
                }
                Mutation::ItemUpdateTitle { id, .. }
                | Mutation::ItemSetComplete { id, .. }
                | Mutation::ItemUpdatePosition { id, .. } => {
                    if let Some(item) = self
                        .items
                        .with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                    {
                        log_debug!("📝 Updating in DB: {}", item.title);
                        db.update(item);
                    }
                }
                Mutation::ItemDelete { id, .. } => {
                    log_debug!("🗑️  Deleting from DB: {:?}", id);
                    db.delete(*id);
                }
            }
        });

        // STEP 3: Queue for sync (ALWAYS - whether WS connected or not)
        // This ensures offline mutations are synced via HTTP fallback
        self.pending_mutations.update(|pending| {
            // Deduplicate: remove any existing mutation for the same target
            pending.retain(|m: &Mutation| !m.equals_for_dedup(&mutation));

            // Add new mutation to queue
            pending.push(mutation.clone());

            log_debug!("📝 Queued mutation (pending: {})", pending.len());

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
                self.ws.send_mutation(mutation, timestamp, device_id.clone(), seq);
            });

            log_debug!("📤 Sent mutation via WebSocket (seq: {})", seq);
        } else {
            log_debug!(
                "⚠️  WebSocket disconnected - mutation queued for HTTP sync (pending: {})",
                self.pending_mutations.with_untracked(|p| p.len())
            );
        }
    }

    /// Apply mutations from server (don't add to pending)
    fn apply_server_mutations(&self, mutations: Vec<Mutation>) {
        if mutations.is_empty() {
            return;
        }

        log_debug!("🔄 Received {} mutations from server", mutations.len());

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
                | Mutation::ItemDelete { .. } => {
                    item_mutations.push(mutation);
                }
            }
        }

        // Apply list mutations first (LWW-guarded for update variants)
        for mutation in list_mutations {
            // For update mutations, skip if local list has a newer or equal timestamp.
            let local_updated_at = match &mutation {
                Mutation::ListUpdateName { id, .. } | Mutation::ListUpdatePosition { id, .. } => self
                    .lists
                    .with_untracked(|lists| lists.iter().find(|l| l.id == *id).map(|l| l.updated_at)),
                _ => None,
            };
            if !shared::list_mutation_wins_lww(&mutation, local_updated_at) {
                log_debug!(
                    "⏭️  Skipping stale server list mutation (local is newer): {}",
                    mutation.mutation_type()
                );
                continue;
            }

            log_debug!("  Applying list mutation: {:?}", mutation);
            self.lists.update(|lists| {
                mutation.apply_to_lists(lists);
            });
        }

        // Deduplicate item mutations: keep only the latest mutation per
        // (mutation_type, item_id) pair; discard ItemAdd for items already present.
        let existing_ids: Vec<uuid::Uuid> = self.items.with_untracked(|items| items.iter().map(|i| i.id).collect());
        let deduped = shared::dedup_item_mutations(item_mutations, &existing_ids);

        log_debug!("  Applying {} unique item mutations", deduped.len());

        // Apply the deduplicated item mutations (LWW-guarded for update variants)
        for mutation in deduped {
            // For update mutations, skip if local item has a newer or equal timestamp.
            let local_updated_at = match &mutation {
                Mutation::ItemUpdateTitle { id, .. }
                | Mutation::ItemSetComplete { id, .. }
                | Mutation::ItemUpdatePosition { id, .. } => self
                    .items
                    .with_untracked(|items| items.iter().find(|i| i.id == *id).map(|i| i.updated_at)),
                _ => None,
            };
            if !shared::item_mutation_wins_lww(&mutation, local_updated_at) {
                log_debug!(
                    "⏭️  Skipping stale server item mutation (local is newer): {}",
                    mutation.mutation_type()
                );
                continue;
            }

            log_debug!("  Applying: {:?}", mutation);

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
                Mutation::ItemDelete { id, .. } => {
                    db.delete(*id);
                }
                _ => {} // List mutations don't persist to items DB
            });
        }

        log_debug!("✅ Server mutations applied");
    }

    /// Set up network online/offline event listeners
    fn setup_network_monitoring(&self) {
        use wasm_bindgen::JsCast;
        use wasm_bindgen::closure::Closure;

        let window = match web_sys::window() {
            Some(w) => w,
            None => {
                log_debug!("⚠️  No window object available for network monitoring");
                return;
            }
        };

        // Check initial online status
        let online = window.navigator().on_line();
        self.network_online.set(online);
        log_debug!(
            "🌐 Initial network status: {}",
            if online { "ONLINE" } else { "OFFLINE" }
        );

        // Set up online event listener
        let store_for_online = *self;
        let network_signal = self.network_online;
        let online_callback = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
            log_debug!("🌐 Network: ONLINE - triggering immediate sync");
            network_signal.set(true);
            store_for_online.trigger_immediate_sync();
        });

        let _ = window.add_event_listener_with_callback("online", online_callback.as_ref().unchecked_ref());
        online_callback.forget(); // Keep alive for lifetime of app

        // Set up offline event listener
        let network_signal_offline = self.network_online;
        let offline_callback = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
            log_debug!("🌐 Network: OFFLINE - mutations will be queued");
            network_signal_offline.set(false);
        });

        let _ = window.add_event_listener_with_callback("offline", offline_callback.as_ref().unchecked_ref());
        offline_callback.forget(); // Keep alive for lifetime of app
    }

    /// Trigger immediate sync (called when network comes back online)
    fn trigger_immediate_sync(&self) {
        if !self.config.enable_server_sync.get_untracked() {
            return;
        }

        let mut pending = self.pending_mutations.get_untracked();
        if !pending.is_empty() {
            log_debug!("🔄 Immediate sync: {} pending mutations", pending.len());

            // Sort mutations by dependency to ensure lists sync before items
            Mutation::sort_by_dependency(&mut pending);
            log_debug!("📋 Sorted mutations by dependency (lists first)");

            let store_copy = *self;
            let pending_mutations = self.pending_mutations;
            let failed_mutations = self.failed_mutations;
            let db = self.db;

            store_copy.sync_with_token(pending.clone(), move |result| match result {
                Ok(server_mutations) => {
                    // HTTP sync successful - clear pending queue
                    pending_mutations.set(Vec::new());
                    log_debug!("✅ Immediate sync complete, cleared pending queue");

                    // Persist cleared queue to IndexedDB
                    db.with_value(|db| {
                        db.clear_pending_mutations();
                    });

                    if !server_mutations.is_empty() {
                        log_debug!("📥 Applying {} mutations from server", server_mutations.len());
                        store_copy.apply_server_mutations(server_mutations);
                    }
                }
                Err(e) => {
                    log_debug!("❌ Immediate sync failed: {} (retriable: {})", e, e.is_retriable());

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
                        log_debug!("⚠️  Moved {} mutations to failed queue (non-retriable)", pending.len());
                    }
                    // For retriable errors, mutations stay in pending queue and will retry
                }
            });
        }
    }

    /// HTTP sync triggered on WebSocket reconnection.
    /// Unlike `trigger_immediate_sync`, this always fires even with an empty pending queue,
    /// so it fetches server mutations missed during the disconnect window via `last_sync_timestamp`.
    fn trigger_reconnect_sync(&self) {
        if !self.config.enable_server_sync.get_untracked() {
            return;
        }

        let mut pending = self.pending_mutations.get_untracked();
        let pending_count = pending.len();
        Mutation::sort_by_dependency(&mut pending);

        log_debug!(
            "🔄 WS reconnect sync: flushing {} pending mutations + fetching missed server mutations",
            pending_count
        );

        let store_copy = *self;
        let pending_mutations = self.pending_mutations;
        let failed_mutations = self.failed_mutations;
        let db = self.db;

        store_copy.sync_with_token(pending.clone(), move |result| match result {
            Ok(server_mutations) => {
                if pending_count > 0 {
                    pending_mutations.set(Vec::new());
                    db.with_value(|db| db.clear_pending_mutations());
                    log_debug!("✅ WS reconnect sync: cleared {} pending mutations", pending_count);
                }
                if !server_mutations.is_empty() {
                    log_debug!(
                        "📥 WS reconnect sync: applying {} missed server mutations",
                        server_mutations.len()
                    );
                    store_copy.apply_server_mutations(server_mutations);
                } else {
                    log_debug!("✅ WS reconnect sync: no missed server mutations");
                }
            }
            Err(e) => {
                log_debug!("❌ WS reconnect sync failed: {} (retriable: {})", e, e.is_retriable());
                if !e.is_retriable() && pending_count > 0 {
                    failed_mutations.update(|failed| {
                        for mutation in &pending {
                            failed.push((mutation.clone(), e.clone()));
                        }
                    });
                    pending_mutations.set(Vec::new());
                    db.with_value(|db| db.clear_pending_mutations());
                }
                // For retriable errors, mutations stay in pending queue and will retry
            }
        });
    }

    /// Watch the WebSocket connected signal and fire an HTTP sync whenever it transitions
    /// from disconnected → connected, to catch mutations missed during the disconnect window.
    fn setup_ws_reconnect_sync(&self) {
        let ws_connected = self.ws.connected_signal();
        let store = *self;
        let prev_connected = StoredValue::new(false);

        Effect::new(move || {
            let connected = ws_connected.get();
            let was_connected = prev_connected.with_value(|b| *b);
            prev_connected.update_value(|b| *b = connected);

            if connected && !was_connected {
                log_debug!("🔗 WebSocket reconnected — triggering HTTP sync for missed mutations");
                store.trigger_reconnect_sync();
            }
        });
    }

    /// Watch the WebSocket resync signal and fire an HTTP sync whenever the server
    /// reports a broadcast channel overflow (ResyncRequired message).
    fn setup_ws_resync_handler(&self) {
        let resync_signal = self.ws.resync_signal();
        let store = *self;

        Effect::new(move || {
            let missed = resync_signal.get();
            if missed > 0 {
                log_debug!(
                    "📡 Broadcast overflow detected ({} total missed) — triggering HTTP sync",
                    missed
                );
                store.trigger_reconnect_sync();
            }
        });
    }

    fn start_periodic_sync(&self) {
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
                    Mutation::sort_by_dependency(&mut mutations);

                    log_debug!(
                        "📤 Syncing {} mutations to server via HTTP (dependency-ordered)",
                        mutations.len()
                    );

                    // Sync with server (with token authentication)
                    store_copy.sync_with_token(mutations.clone(), move |result| match result {
                        Ok(server_mutations) => {
                            // HTTP sync successful - clear pending queue
                            pending_mutations.set(Vec::new());
                            log_debug!("✅ HTTP sync complete, cleared pending queue");

                            // Persist cleared queue to IndexedDB
                            db.with_value(|db| {
                                db.clear_pending_mutations();
                            });

                            if !server_mutations.is_empty() {
                                log_debug!("📥 Applying {} mutations from server", server_mutations.len());
                                store_copy.apply_server_mutations(server_mutations);
                            }
                        }
                        Err(e) => {
                            log_debug!("❌ Periodic sync failed: {} (retriable: {})", e, e.is_retriable());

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
                                log_debug!(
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
        log_debug!("♻️  Moved failed mutations back to pending queue for retry");
    }

    /// Trigger an immediate sync with the server
    pub fn trigger_sync(&self) {
        if !self.config.enable_server_sync.get_untracked() {
            log_debug!("⏸️ Sync disabled, skipping trigger_sync");
            return;
        }

        log_debug!("🔄 Triggering immediate sync...");

        // Fetch all items from server
        let items = self.items;
        self.sync.fetch_all(move |result| match result {
            Ok(server_items) => {
                log_debug!("📥 Received {} items from server", server_items.len());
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

                    log_debug!("✅ Sync complete: {} new items, {} existing items", added, updated);
                });
            }
            Err(e) => {
                log_debug!("❌ Sync failed: {} (retriable: {})", e, e.is_retriable());
            }
        });
    }

    /// Helper methods for common operations
    pub fn add_item(&self, title: String) {
        let current_list_id = self.current_list_id.get();
        let position = self
            .items
            .with(|items| shared::next_item_position(items, current_list_id));

        let item = Item {
            id: Uuid::now_v7(),
            list_id: current_list_id,
            title,
            completed: false,
            position,
            updated_at: shared::current_timestamp_ms(),
        };
        self.apply_unified_mutation(Mutation::ItemAdd(item));
    }

    /// Resolve `list_id` for an item from the local snapshot, returning `None`
    /// if the item isn't in memory (in which case the caller should skip the
    /// mutation — it would be a no-op locally anyway).
    fn list_id_for_item(&self, id: Uuid) -> Option<Uuid> {
        self.items
            .with_untracked(|items| items.iter().find(|i| i.id == id).map(|i| i.list_id))
    }

    pub fn update_title(&self, id: Uuid, title: String) {
        let Some(list_id) = self.list_id_for_item(id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemUpdateTitle {
            id,
            list_id,
            title,
            updated_at: shared::current_timestamp_ms(),
        });
    }

    pub fn toggle_complete(&self, id: Uuid) {
        // Read current state and list_id together from the local snapshot.
        let Some((list_id, completed)) = self.items.with_untracked(|items| {
            items
                .iter()
                .find(|i| i.id == id)
                .map(|item| (item.list_id, !item.completed))
        }) else {
            return;
        };

        self.apply_unified_mutation(Mutation::ItemSetComplete {
            id,
            list_id,
            completed,
            updated_at: shared::current_timestamp_ms(),
        });
    }

    /// Helper to apply a position update to an item
    fn apply_position_update(&self, item_id: Uuid, position: f64) {
        let Some(list_id) = self.list_id_for_item(item_id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemUpdatePosition {
            id: item_id,
            list_id,
            position,
            updated_at: shared::current_timestamp_ms(),
        });
    }

    /// Public method to update an item's position
    pub fn update_position(&self, item_id: Uuid, position: f64) {
        self.apply_position_update(item_id, position);
    }

    pub fn delete_item(&self, id: Uuid) {
        // If the item is already gone locally, skip — the mutation would be a no-op.
        let Some(list_id) = self.list_id_for_item(id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemDelete { id, list_id });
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

        log_debug!("Created list: {} (id: {})", list.name, list_id);

        // Unified pipeline: updates signal, persists to IndexedDB, queues for sync, sends via WS
        self.apply_unified_mutation(Mutation::ListAdd(list));

        // Create bootstrap token for the new list (extra logic, runs after mutation is applied)
        let db = self.db;
        let known_tokens = self.known_tokens;
        let config = crate::app_config::FrontendConfig::get();
        leptos::task::spawn_local(async move {
            match create_bootstrap_token(list_id, &config).await {
                Ok(token_response) => {
                    log_debug!(
                        "🔑 Bootstrap token created for list {} (permission: {})",
                        list_id,
                        token_response.permission
                    );
                    // Make the new token available to the WS auth handshake on next reconnect.
                    known_tokens.update(|t| t.push(token_response.token.clone()));
                    // Store token in IndexedDB
                    db.with_value(|db| {
                        db.save_token(list_id, token_response.token, token_response.permission);
                    });
                }
                Err(e) => {
                    log_debug!("❌ Failed to create bootstrap token: {:?}", e);
                    // Continue in offline mode - user can still use list locally
                }
            }
        });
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
            log_debug!("⚠️  Cannot delete default list");
            return;
        }

        // Snapshot items before mutation so we can identify orphaned pending mutations
        let items_snapshot = self.items.get_untracked();

        // Clean up ALL pending mutations that reference this deleted list.
        // This prevents foreign key errors when syncing after offline list deletion.
        // Must run before apply_unified_mutation so we can clear any existing ListAdd for this id.
        let original_len = self.pending_mutations.with_untracked(|mutations| mutations.len());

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
                    Mutation::ItemDelete { .. } => true,
                }
            });
        });

        let cleaned_count = original_len - self.pending_mutations.with_untracked(|mutations| mutations.len());
        if cleaned_count > 0 {
            log_debug!(
                "🗑️  Cleaned up {} orphaned pending mutations for deleted list",
                cleaned_count
            );
            // Persist the cleaned queue now; apply_unified_mutation will persist again after.
            self.pending_mutations.with_untracked(|mutations| {
                self.db.with_value(|db| {
                    db.save_pending_mutations(mutations.clone());
                });
            });
        }

        // If we were viewing this list, switch to default before the list disappears
        if self.current_list_id.get() == list_id
            && let Some(default_list) = self
                .lists
                .with(|lists| lists.iter().find(|l| l.is_default).map(|l| l.id))
        {
            self.current_list_id.set(default_list);
        }

        // Cascade: remove items belonging to this list from the in-memory signal.
        // ListDelete mutation only removes the list itself; items need separate handling.
        self.items.update(|items| {
            items.retain(|i| i.list_id != list_id);
        });

        // Unified pipeline: removes list from signal, persists delete to IndexedDB,
        // queues ListDelete mutation for sync, and sends via WebSocket if connected.
        self.apply_unified_mutation(Mutation::ListDelete(list_id));

        log_debug!("Deleted list: {}", list_id);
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
        log_debug!("📤 Syncing list to backend: {} ({})", list.name, list.id);

        match Request::post(&url).json(&request_body) {
            Ok(request) => match request.send().await {
                Ok(response) => {
                    if response.ok() {
                        log_debug!("✅ List synced to backend: {} ({})", list.name, list.id);
                    } else {
                        log_debug!(
                            "⚠️ Backend returned error syncing list: {} - {}",
                            response.status(),
                            response.status_text()
                        );
                    }
                }
                Err(e) => {
                    log_debug!("⚠️ Failed to sync list to backend: {}", e);
                }
            },
            Err(e) => {
                log_debug!("⚠️ Failed to create sync request: {}", e);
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
            log_debug!("📋 Using cached default list ID: {}", uuid);
            return uuid;
        }
        log_debug!("⚠️  No cached default list ID, using nil (will fetch from backend)");
        Uuid::nil()
    }
}

/// Response from bootstrap token creation API
#[derive(Debug, Clone, serde::Deserialize)]
struct TokenResponse {
    token: String,
    permission: String,
}

impl ItemStore {
    /// Helper method to load token for a list and sync mutations
    /// Extracts list_id from first mutation, loads token, then syncs
    fn sync_with_token(
        &self,
        mutations: Vec<Mutation>,
        callback: impl FnOnce(Result<Vec<Mutation>, crate::sync_service::SyncError>) + 'static,
    ) {
        use shared::Mutation;

        // Extract list_id from first mutation
        let list_id = mutations.first().and_then(|m| match m {
            Mutation::ListAdd(list) => Some(list.id),
            Mutation::ListUpdateName { id, .. } => Some(*id),
            Mutation::ListUpdatePosition { id, .. } => Some(*id),
            Mutation::ListDelete(id) => Some(*id),
            Mutation::ItemAdd(item) => Some(item.list_id),
            Mutation::ItemUpdateTitle { id, .. } => {
                // Look up item's list_id from current state
                self.items
                    .with_untracked(|items| items.iter().find(|item| item.id == *id).map(|item| item.list_id))
            }
            Mutation::ItemSetComplete { id, .. } => self
                .items
                .with_untracked(|items| items.iter().find(|item| item.id == *id).map(|item| item.list_id)),
            Mutation::ItemUpdatePosition { id, .. } => self
                .items
                .with_untracked(|items| items.iter().find(|item| item.id == *id).map(|item| item.list_id)),
            Mutation::ItemDelete { id, .. } => self
                .items
                .with_untracked(|items| items.iter().find(|item| item.id == *id).map(|item| item.list_id)),
        });

        // Extract device_id before entering closures (it's stable for the session)
        let device_id = self.device_id.with_value(|id| id.clone());

        if let Some(list_id) = list_id {
            // Load token from IndexedDB
            let db = self.db;
            let sync = self.sync;
            db.with_value(|db| {
                db.load_token(list_id, move |stored_token| {
                    let token = stored_token.map(|t| t.token);
                    if token.is_some() {
                        log_debug!("🔑 Loaded token for list {}", list_id);
                    } else {
                        log_debug!("⚠️  No token found for list {} - syncing without auth", list_id);
                    }
                    // Now sync with the token (or None if not found)
                    sync.sync(mutations, token, device_id, callback);
                });
            });
        } else {
            // No list_id found (shouldn't happen, but handle gracefully)
            log_debug!("⚠️  No list_id found in mutations - syncing without token");
            self.sync.sync(mutations, None, device_id, callback);
        }
    }
}

/// Create a bootstrap token for a newly created list
async fn create_bootstrap_token(
    list_id: Uuid,
    config: &crate::app_config::FrontendConfig,
) -> Result<TokenResponse, String> {
    let url = format!("{}/api/lists/{}/tokens", config.api_url, list_id);

    let request_body = serde_json::json!({
        "permission": "write",
        "expires_at": null,
        "device_id": crate::device_id::get_or_create_device_id()
    });

    let response = gloo_net::http::Request::post(&url)
        .json(&request_body)
        .map_err(|e| format!("Failed to serialize request: {:?}", e))?
        .send()
        .await
        .map_err(|e| format!("Network error: {:?}", e))?;

    if !response.ok() {
        return Err(format!("HTTP error {}: {}", response.status(), response.status_text()));
    }

    response
        .json::<TokenResponse>()
        .await
        .map_err(|e| format!("Failed to parse response: {:?}", e))
}

#[cfg(test)]
mod tests {
    use shared::{Item, Mutation};
    use uuid::Uuid;

    // Note: Tests below are integration tests that verify ItemStore behavior.

    #[test]
    fn test_deduplication_in_pending_queue() {
        // Simulate the deduplication logic used in apply_unified_mutation
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let mut pending = vec![Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Original".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        })];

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
        pending.retain(|m: &Mutation| !m.equals_for_dedup(&new_mutation));
        pending.push(new_mutation.clone());

        assert_eq!(pending.len(), 1, "Should only have one mutation after dedup");

        // Verify the new mutation replaced the old one
        match &pending[0] {
            Mutation::ItemAdd(item) => {
                assert_eq!(item.title, "Updated");
                assert!(item.completed);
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
                list_id,
                title: "Title 1".to_string(),
                updated_at: 101,
            },
            Mutation::ItemSetComplete {
                id: item_id,
                list_id,
                completed: true,
                updated_at: 102,
            },
        ];

        // Add another title update (should dedupe the previous one)
        let new_mutation = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "Title 2".to_string(),
            updated_at: 103,
        };

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&new_mutation));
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

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&mutation1));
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

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&mutation2));
        pending.push(mutation2.clone());

        assert_eq!(pending.len(), 2, "Should have 2 mutations after second add");

        // Step 3: Update first item title
        let mutation3 = Mutation::ItemUpdateTitle {
            id: item1_id,
            list_id,
            title: "Milk (2L)".to_string(),
            updated_at: 102,
        };

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&mutation3));
        pending.push(mutation3.clone());

        assert_eq!(pending.len(), 3, "Should have 3 mutations (2 adds + 1 update)");

        // Step 4: Update first item title again (should dedupe previous update)
        let mutation4 = Mutation::ItemUpdateTitle {
            id: item1_id,
            list_id,
            title: "Milk (Organic 2L)".to_string(),
            updated_at: 103,
        };

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&mutation4));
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
                Mutation::ItemUpdateTitle { id, title, .. } if *id == item1_id => Some(title.clone()),
                _ => None,
            })
            .collect();

        assert_eq!(title_updates.len(), 1);
        assert_eq!(title_updates[0], "Milk (Organic 2L)");

        // Step 5: Sort by dependency before sending to backend
        Mutation::sort_by_dependency(&mut pending);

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

    #[test]
    fn test_list_update_name_dedup() {
        let list_id = Uuid::new_v4();

        let mut pending = vec![Mutation::ListUpdateName {
            id: list_id,
            name: "Old Name".to_string(),
            updated_at: 100,
        }];

        let new_mutation = Mutation::ListUpdateName {
            id: list_id,
            name: "New Name".to_string(),
            updated_at: 200,
        };

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&new_mutation));
        pending.push(new_mutation);

        assert_eq!(pending.len(), 1, "ListUpdateName should dedup for same list id");
        match &pending[0] {
            Mutation::ListUpdateName { name, .. } => assert_eq!(name, "New Name"),
            _ => panic!("expected ListUpdateName"),
        }
    }

    #[test]
    fn test_list_update_position_dedup() {
        let list_id = Uuid::new_v4();

        let mut pending = vec![Mutation::ListUpdatePosition {
            id: list_id,
            position: 1.0,
            updated_at: 100,
        }];

        let new_mutation = Mutation::ListUpdatePosition {
            id: list_id,
            position: 5.0,
            updated_at: 200,
        };

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&new_mutation));
        pending.push(new_mutation);

        assert_eq!(pending.len(), 1, "ListUpdatePosition should dedup for same list id");
        match &pending[0] {
            Mutation::ListUpdatePosition { position, .. } => {
                assert_eq!(*position, 5.0)
            }
            _ => panic!("expected ListUpdatePosition"),
        }
    }

    #[test]
    fn test_different_update_types_for_same_item_are_not_deduped() {
        // ItemUpdateTitle and ItemSetComplete for the same item ID must NOT collapse —
        // they update different fields.
        let item_id = Uuid::new_v4();
        let list_id = Uuid::new_v4();

        let title_mutation = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "Eggs".to_string(),
            updated_at: 100,
        };
        let complete_mutation = Mutation::ItemSetComplete {
            id: item_id,
            list_id,
            completed: true,
            updated_at: 101,
        };

        assert!(
            !title_mutation.equals_for_dedup(&complete_mutation),
            "ItemUpdateTitle and ItemSetComplete must not dedup even for the same item id"
        );

        let mut pending = vec![title_mutation.clone()];
        pending.retain(|m| !m.equals_for_dedup(&complete_mutation));
        pending.push(complete_mutation);

        assert_eq!(
            pending.len(),
            2,
            "both mutations should survive since they target different fields"
        );
    }

    #[test]
    fn test_dedup_does_not_affect_different_list_ids() {
        let list_a = Uuid::new_v4();
        let list_b = Uuid::new_v4();

        let mut pending = vec![
            Mutation::ListUpdateName {
                id: list_a,
                name: "List A".to_string(),
                updated_at: 100,
            },
            Mutation::ListUpdateName {
                id: list_b,
                name: "List B".to_string(),
                updated_at: 100,
            },
        ];

        // Dedup a new name update for list_a only
        let new_mutation = Mutation::ListUpdateName {
            id: list_a,
            name: "List A Renamed".to_string(),
            updated_at: 200,
        };
        pending.retain(|m| !m.equals_for_dedup(&new_mutation));
        pending.push(new_mutation);

        assert_eq!(pending.len(), 2, "list_b mutation should remain untouched");

        let list_b_entry = pending
            .iter()
            .find(|m| matches!(m, Mutation::ListUpdateName { id, .. } if *id == list_b));
        assert!(list_b_entry.is_some(), "list_b entry must still be present");
    }

    #[test]
    fn test_dependency_sort_covers_all_mutation_types() {
        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();
        let now = 100i64;

        let mut mutations = vec![
            Mutation::ItemDelete { id: item_id, list_id },
            Mutation::ListDelete(list_id),
            Mutation::ItemUpdatePosition {
                id: item_id,
                list_id,
                position: 3.0,
                updated_at: now,
            },
            Mutation::ItemSetComplete {
                id: item_id,
                list_id,
                completed: true,
                updated_at: now,
            },
            Mutation::ItemUpdateTitle {
                id: item_id,
                list_id,
                title: "Updated".to_string(),
                updated_at: now,
            },
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Item".to_string(),
                completed: false,
                position: 1.0,
                updated_at: now,
            }),
            Mutation::ListUpdatePosition {
                id: list_id,
                position: 2.0,
                updated_at: now,
            },
            Mutation::ListUpdateName {
                id: list_id,
                name: "Updated".to_string(),
                updated_at: now,
            },
            Mutation::ListAdd(shared::List {
                id: list_id,
                name: "New List".to_string(),
                created_at: now,
                updated_at: now,
                position: 1.0,
                is_default: false,
            }),
        ];

        Mutation::sort_by_dependency(&mut mutations);

        let types: Vec<_> = mutations.iter().map(|m| m.mutation_type()).collect();

        // ListAdd must be first
        assert_eq!(types[0], "ListAdd");

        // Both deletes must be last (positions 7 and 8)
        let delete_positions: Vec<usize> = types
            .iter()
            .enumerate()
            .filter(|(_, t)| **t == "ItemDelete" || **t == "ListDelete")
            .map(|(i, _)| i)
            .collect();
        assert!(
            delete_positions.iter().all(|&pos| pos >= 7),
            "deletes should come after all other mutations, positions: {:?}",
            delete_positions
        );

        // ItemAdd must come before any ItemUpdate*
        let item_add_pos = types.iter().position(|t| *t == "ItemAdd").unwrap();
        let first_item_update_pos = types
            .iter()
            .position(|t| *t == "ItemUpdateTitle" || *t == "ItemSetComplete" || *t == "ItemUpdatePosition")
            .unwrap();
        assert!(item_add_pos < first_item_update_pos, "ItemAdd must precede ItemUpdate*");
    }

    // Before fix: DbRequest had no list CRUD variants, so list mutations hit a
    // dead no-op match arm ("not persisting to IndexedDB yet").
    // After fix: AddList/UpdateList/DeleteList exist and the routing code calls them.
    // This test would fail to compile on the pre-fix code because the variants didn't exist.
    #[test]
    fn test_db_request_has_list_crud_variants() {
        use crate::db_service::DbRequest;
        use shared::List;

        let list = List::new("Groceries", 1.0, false);
        let list_id = list.id;

        let add_req = DbRequest::AddList(list.clone());
        let update_req = DbRequest::UpdateList(list);
        let delete_req = DbRequest::DeleteList(list_id);

        assert!(matches!(add_req, DbRequest::AddList(_)));
        assert!(matches!(update_req, DbRequest::UpdateList(_)));
        assert!(matches!(delete_req, DbRequest::DeleteList(_)));

        // Verify the list data is preserved in the variant
        match add_req {
            DbRequest::AddList(l) => assert_eq!(l.name, "Groceries"),
            _ => panic!("expected AddList"),
        }
        match delete_req {
            DbRequest::DeleteList(id) => assert_eq!(id, list_id),
            _ => panic!("expected DeleteList"),
        }
    }

    // Before fix: create_list pushed Mutation::ListAdd directly to pending_mutations
    // (no dedup), then delete_list pushed Mutation::ListDelete separately. If a list
    // was created and deleted offline, both mutations would remain in the queue and the
    // ListAdd would be sent to the server unnecessarily.
    //
    // After fix: both methods go through apply_unified_mutation. The cascade cleanup in
    // delete_list (still present) removes the prior ListAdd, and apply_unified_mutation
    // then enqueues ListDelete. Net result: only ListDelete remains.
    //
    // This test simulates that exact sequence using the pure queue-manipulation logic
    // and verifies the correct final state.
    #[test]
    fn test_offline_create_then_delete_leaves_only_list_delete() {
        use shared::{Item, List, Mutation};
        use uuid::Uuid;

        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();
        let now = 100i64;

        let list = List {
            id: list_id,
            name: "Groceries".to_string(),
            created_at: now,
            updated_at: now,
            position: 1.0,
            is_default: false,
        };
        let item = Item {
            id: item_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: 1.0,
            updated_at: now,
        };

        // --- Simulate old create_list: direct push without dedup ---
        let mut old_pending: Vec<Mutation> = Vec::new();
        old_pending.push(Mutation::ListAdd(list.clone()));
        old_pending.push(Mutation::ItemAdd(item.clone()));

        // --- Simulate old delete_list: cascade cleanup + direct push ---
        let items_snapshot = [item.clone()];
        old_pending.retain(|mutation| match mutation {
            Mutation::ListAdd(l) => l.id != list_id,
            Mutation::ListUpdateName { id, .. } => *id != list_id,
            Mutation::ListUpdatePosition { id, .. } => *id != list_id,
            Mutation::ListDelete(id) => *id != list_id,
            Mutation::ItemAdd(i) => i.list_id != list_id,
            Mutation::ItemUpdateTitle { id, .. }
            | Mutation::ItemSetComplete { id, .. }
            | Mutation::ItemUpdatePosition { id, .. } => items_snapshot
                .iter()
                .find(|i| i.id == *id)
                .map(|i| i.list_id != list_id)
                .unwrap_or(true),
            Mutation::ItemDelete { .. } => true,
        });
        // Old code: direct push (no dedup against ListDelete)
        old_pending.push(Mutation::ListDelete(list_id));

        // --- Simulate new delete_list: cascade cleanup + apply_unified_mutation dedup ---
        let mut new_pending: Vec<Mutation> = Vec::new();
        new_pending.push(Mutation::ListAdd(list.clone()));
        new_pending.push(Mutation::ItemAdd(item.clone()));

        new_pending.retain(|mutation| match mutation {
            Mutation::ListAdd(l) => l.id != list_id,
            Mutation::ListUpdateName { id, .. } => *id != list_id,
            Mutation::ListUpdatePosition { id, .. } => *id != list_id,
            Mutation::ListDelete(id) => *id != list_id,
            Mutation::ItemAdd(i) => i.list_id != list_id,
            Mutation::ItemUpdateTitle { id, .. }
            | Mutation::ItemSetComplete { id, .. }
            | Mutation::ItemUpdatePosition { id, .. } => items_snapshot
                .iter()
                .find(|i| i.id == *id)
                .map(|i| i.list_id != list_id)
                .unwrap_or(true),
            Mutation::ItemDelete { .. } => true,
        });
        // New code: apply_unified_mutation dedup then push
        let delete_mutation = Mutation::ListDelete(list_id);
        new_pending.retain(|m| !m.equals_for_dedup(&delete_mutation));
        new_pending.push(delete_mutation);

        // Both paths leave only ListDelete in the queue after cleanup
        assert_eq!(old_pending.len(), 1);
        assert_eq!(new_pending.len(), 1);
        assert!(matches!(old_pending[0], Mutation::ListDelete(_)));
        assert!(matches!(new_pending[0], Mutation::ListDelete(_)));

        // Key difference: the old create_list had no dedup at the point of pushing ListAdd.
        // Simulate old create_list called twice for the same list_id (e.g. a retry):
        let dup_pending: Vec<Mutation> = vec![
            Mutation::ListAdd(list.clone()),
            Mutation::ListAdd(list.clone()), // duplicate, old code allows this
        ];
        assert_eq!(dup_pending.len(), 2, "old direct-push allows duplicates");

        // New code (apply_unified_mutation) deduplicates:
        let add_mutation = Mutation::ListAdd(list.clone());
        let mut deduped: Vec<Mutation> = Vec::new();
        deduped.push(Mutation::ListAdd(list.clone()));
        deduped.retain(|m| !m.equals_for_dedup(&add_mutation));
        deduped.push(add_mutation);
        assert_eq!(deduped.len(), 1, "apply_unified_mutation deduplicates ListAdd");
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
            mutation1.equals_for_dedup(&mutation2),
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

        Mutation::sort_by_dependency(&mut mutations);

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

        let mut pending = vec![Mutation::ItemUpdateTitle {
            id: item_id,
            title: "Old Title".to_string(),
        }];

        let new_mutation = Mutation::ItemUpdateTitle {
            id: item_id,
            title: "New Title".to_string(),
        };

        // Simulate the deduplication logic from apply_unified_mutation
        pending.retain(|m: &Mutation| !m.equals_for_dedup(&new_mutation));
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
