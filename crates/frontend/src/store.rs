use crate::log_debug;
use crate::{
    config::AppConfig,
    db_service::{DbService, StoredToken, change_pending},
    device_id,
    sync_service::{SyncError, SyncService},
    ws_service::WebSocketService,
};
use leptos::prelude::*;
use shared::{Item, List, Mutation, Permission};
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;
use wasm_bindgen::JsCast;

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
    /// The part of the stored queue that this tab knows about.
    stored_pending: StoredValue<Vec<Mutation>>,
    /// Mutations that failed permanently (non-retriable errors)
    /// These need user intervention or special handling
    failed_mutations: RwSignal<Vec<(Mutation, SyncError)>>,
    config: AppConfig,
    network_online: RwSignal<bool>,
    current_list_id: RwSignal<Uuid>,
    /// Stable device identifier for mutation ordering
    device_id: StoredValue<String>,
    /// All capability tokens this client knows about. Read by the WS service
    /// when sending the `Auth` handshake; appended to when a new bootstrap
    /// or shared-link token is saved.
    known_tokens: RwSignal<Vec<String>>,
    tokens_by_list: RwSignal<HashMap<Uuid, String>>,
    /// Lists whose token only grants read access; no local change to them may be made or queued.
    read_only_lists: RwSignal<HashSet<Uuid>>,
    /// Per-list sync cursor (the server's `list_seq`); `None` means the list still needs a snapshot.
    cursors: StoredValue<HashMap<Uuid, i64>>,
    /// Bumped when a WebSocket mutation arrives out of sequence, so the HTTP sync catches up.
    gap_detected: RwSignal<u64>,
    sync_in_flight: StoredValue<bool>,
    unclaimable_lists: StoredValue<HashSet<Uuid>>,
    /// First tokens generated for this device's lists, until they are safely in IndexedDB.
    claims: StoredValue<HashMap<Uuid, String>>,
    /// Lists whose token the server rejected; kept locally but no longer synced.
    revoked_lists: StoredValue<HashSet<Uuid>>,
    /// Highest `updated_at` this device has stamped, so stamps never go backwards.
    last_stamp: StoredValue<i64>,
    /// The server's protocol version when it is newer than this build's; drives the update banner.
    newer_server_protocol: RwSignal<Option<u32>>,
    /// Set when a full round was wanted but could not run, or a list failed with a
    /// retriable error; the next periodic tick then syncs every known list.
    full_round_owed: StoredValue<bool>,
    storage_ready: StoredValue<bool>,
    shown_items: Memo<Vec<Item>>,
    /// A deletion the user can still undo. The item stays in `items`, hidden from
    /// `shown_items`, and no `ItemDelete` exists yet.
    deferred_delete: RwSignal<Option<DeferredDelete>>,
    deferred_delete_serial: StoredValue<u64>,
    deleted_items: StoredValue<DeletedItems>,
    snapshot_cursors: StoredValue<HashMap<Uuid, i64>>,
}

/// Items the server has said are deleted. Its messages can overtake each other, so one sent before a
/// deletion may arrive after it and still carry the item. Our own unsent deletions are not included:
/// the server may refuse them.
#[derive(Default)]
struct DeletedItems(HashSet<(Uuid, Uuid)>);

impl DeletedItems {
    fn apply_from_server(&mut self, mutation: &Mutation, items: &mut Vec<Item>) {
        match mutation {
            Mutation::ItemDelete { id, list_id } => {
                self.0.insert((*list_id, *id));
            }
            Mutation::ItemAdd(item) if self.contains(item) => return,
            _ => {}
        }
        mutation.apply_to_items(items);
    }

    fn contains(&self, item: &Item) -> bool {
        self.0.contains(&(item.list_id, item.id))
    }

    fn forget_list(&mut self, list_id: Uuid) {
        self.0.retain(|(list, _)| *list != list_id);
    }
}

/// See [`ItemStore::delete_item_with_undo`].
#[derive(Clone, Debug, PartialEq)]
pub struct DeferredDelete {
    pub id: Uuid,
    pub title: String,
    /// The item next to it, which takes the focus once the deletion can't be undone.
    pub neighbour: Option<Uuid>,
    /// Tells apart two deletions of the same item.
    pub serial: u64,
}

/// How long a deletion can be undone.
pub const UNDO_WINDOW_MS: u32 = 8_000;

impl ItemStore {
    pub fn new(db: DbService, sync: SyncService, config: AppConfig) -> Self {
        let items = RwSignal::new(Vec::new());
        let lists = RwSignal::new(Vec::new());
        let pending_mutations = RwSignal::new(Vec::new());
        let stored_pending = StoredValue::new(Vec::new());
        let failed_mutations = RwSignal::new(Vec::new());
        let db_stored = StoredValue::new(db);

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
        let cursors = StoredValue::new(cursors_read());
        let gap_detected = RwSignal::new(0u64);
        let deleted_items = StoredValue::new(DeletedItems::default());
        let snapshot_cursors = StoredValue::new(HashMap::<Uuid, i64>::new());

        let known_tokens = RwSignal::new(Vec::<String>::new());

        // Create WebSocket service to handle real-time sync with unified mutations
        let ws = WebSocketService::new(
            {
                let db = db_stored;
                move |mutation: Mutation, seq: i64| {
                    let list_id = mutation.list_id();
                    let cursor = cursors.with_value(|c| c.get(&list_id).copied());
                    match cursor {
                        Some(current) if seq <= current => {
                            log_debug!(
                                "⏭️  WebSocket mutation seq {} already covered by cursor {}",
                                seq,
                                current
                            );
                        }
                        Some(current) if seq == current + 1 => {
                            cursors.update_value(|c| {
                                c.insert(list_id, seq);
                            });
                            cursors_write(&cursors.get_value());
                        }
                        Some(current) => {
                            log_debug!(
                                "⚠️  WebSocket gap for list {}: cursor {}, got seq {}",
                                list_id,
                                current,
                                seq
                            );
                            gap_detected.update(|n| *n += 1);
                        }
                        None => {}
                    }

                    pending_mutations.update(|pending| {
                        let original_len = pending.len();
                        confirm_pending(pending, &mutation);
                        let removed = original_len - pending.len();
                        if removed > 0 {
                            log_debug!(
                                "✅ Removed {} mutation(s) from pending queue (confirmed by server)",
                                removed
                            );
                            db.with_value(|db| persist_pending(pending, stored_pending, db));
                        }
                    });

                    // A snapshot leaves out items deleted before it, so an add from before it could bring one back.
                    if snapshot_cursors.with_value(|c| c.get(&list_id).is_some_and(|cursor| seq <= *cursor)) {
                        return;
                    }

                    lists.update(|lists| {
                        mutation.apply_to_lists(lists);
                    });
                    items.update(|items| {
                        deleted_items.update_value(|deleted| deleted.apply_from_server(&mutation, items));
                    });

                    // Persist to IndexedDB based on mutation type
                    db.with_value(|db| {
                        match &mutation {
                            // List mutations - persist to IndexedDB individually
                            Mutation::ListAdd(List { id, .. })
                            | Mutation::ListUpdateName { id, .. }
                            | Mutation::ListUpdatePosition { id, .. } => {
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
                            Mutation::ItemAdd(Item { id, .. })
                            | Mutation::ItemUpdateTitle { id, .. }
                            | Mutation::ItemSetComplete { id, .. }
                            | Mutation::ItemUpdatePosition { id, .. }
                            | Mutation::ItemUpdateNotes { id, .. } => {
                                if let Some(item) =
                                    items.with_untracked(|items| items.iter().find(|i| i.id == *id).cloned())
                                {
                                    db.update(item);
                                }
                            }
                            Mutation::ItemDelete { id, .. } => {
                                if !items.with_untracked(|items| items.iter().any(|i| i.id == *id)) {
                                    db.delete(*id);
                                }
                            }
                        }
                    });
                }
            },
            // tokens_provider: read the latest set of known tokens for each
            // (re)connection attempt so newly minted tokens are picked up.
            move || known_tokens.get_untracked(),
        );

        let deferred_delete = RwSignal::new(None::<DeferredDelete>);
        let shown_items = Memo::new(move |_| {
            let hidden = deferred_delete.with(|d| d.as_ref().map(|d| d.id));
            items.with(|items: &Vec<Item>| items.iter().filter(|i| Some(i.id) != hidden).cloned().collect())
        });

        // Initialize current_list_id from localStorage or fetch from backend
        let current_list_id = RwSignal::new(Self::get_cached_default_list_id());

        let store = Self {
            items,
            lists,
            db: db_stored,
            sync,
            ws,
            pending_mutations,
            stored_pending,
            failed_mutations,
            config,
            network_online,
            current_list_id,
            device_id,
            known_tokens,
            tokens_by_list: RwSignal::new(HashMap::new()),
            read_only_lists: RwSignal::new(HashSet::new()),
            cursors,
            gap_detected,
            sync_in_flight: StoredValue::new(false),
            unclaimable_lists: StoredValue::new(HashSet::new()),
            claims: StoredValue::new(HashMap::new()),
            revoked_lists: StoredValue::new(HashSet::new()),
            last_stamp: StoredValue::new(0),
            newer_server_protocol: RwSignal::new(None),
            full_round_owed: StoredValue::new(false),
            storage_ready: StoredValue::new(false),
            shown_items,
            deferred_delete,
            deferred_delete_serial: StoredValue::new(0),
            deleted_items,
            snapshot_cursors,
        };

        reconnect_ws_when_tokens_change(known_tokens, ws);
        store.restore_local_state();

        store.setup_network_monitoring();
        store.commit_deferred_delete_when_hidden();

        // Trigger HTTP sync on WebSocket reconnect to catch missed mutations
        store.setup_ws_reconnect_sync();

        // Trigger HTTP sync when server reports broadcast channel overflow
        store.setup_ws_resync_handler();
        store.setup_server_protocol_watch();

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

        if let Err(_msg) = mutation.validate() {
            log_debug!("⛔ Rejected invalid mutation: {}", _msg);
            return;
        }
        if self.holds_read_only(mutation.list_id()) {
            log_debug!("⛔ Rejected {} on a read-only list", mutation.mutation_type());
            return;
        }

        self.apply_locally(&mutation);
        self.persist_entity(&mutation);
        self.enqueue_pending(&mutation);
        self.send_over_ws_if_subscribed(mutation);
    }

    /// Whether this device may only read the list. Tracks, so the UI follows an upgrade.
    pub fn is_read_only(&self, list_id: Uuid) -> bool {
        self.read_only_lists.with(|r| r.contains(&list_id))
    }

    fn holds_read_only(&self, list_id: Uuid) -> bool {
        self.read_only_lists.with_untracked(|r| r.contains(&list_id))
    }

    fn apply_locally(&self, mutation: &Mutation) {
        self.lists.update(|lists| mutation.apply_to_lists(lists));
        self.items.update(|items| mutation.apply_to_items(items));
    }

    fn persist_pending(&self, pending: &[Mutation]) {
        self.db
            .with_value(|db| persist_pending(pending, self.stored_pending, db));
    }

    fn enqueue_pending(&self, mutation: &Mutation) {
        self.pending_mutations.update(|pending| {
            pending.retain(|m: &Mutation| !m.equals_for_dedup(mutation));
            pending.push(mutation.clone());
            log_debug!("📝 Queued mutation (pending: {})", pending.len());
            self.persist_pending(pending);
        });
    }

    fn send_over_ws_if_subscribed(&self, mutation: Mutation) {
        if !self.ws.is_subscribed(mutation.list_id()) {
            log_debug!(
                "⚠️  WebSocket not authenticated for this list - mutation queued for HTTP sync (pending: {})",
                self.pending_mutations.with_untracked(|p| p.len())
            );
            return;
        }
        self.device_id.with_value(|device_id| {
            self.ws.send_mutation(mutation, device_id.clone());
        });
        log_debug!("📤 Sent mutation via WebSocket");
    }

    /// Tokens load first so that a read-only list never renders as editable.
    fn restore_local_state(&self) {
        let store = *self;
        self.db.with_value(|db| {
            db.load_all_tokens(move |stored| {
                store.read_only_lists.set(
                    stored
                        .iter()
                        .filter(|t| is_read_permission(&t.permission))
                        .filter_map(|t| Uuid::parse_str(&t.list_id).ok())
                        .collect(),
                );
                store.restore_lists_and_items(stored);
            });
        });
    }

    fn restore_lists_and_items(&self, stored_tokens: Vec<StoredToken>) {
        let store = *self;
        let db = self.db.with_value(|db| db.clone());
        let db_for_items = db.clone();
        db.load_lists(move |mut loaded_lists| {
            log_debug!("📦 Loaded {} lists from IndexedDB", loaded_lists.len());
            loaded_lists.sort_by(|a, b| a.position.cmp(&b.position));
            if !loaded_lists.is_empty() {
                let cached_default = Self::get_cached_default_list_id();
                if cached_default != Uuid::nil() && loaded_lists.iter().any(|l| l.id == cached_default) {
                    store.current_list_id.set(cached_default);
                } else if let Some(first_list) = loaded_lists.first() {
                    store.current_list_id.set(first_list.id);
                }
                store.lists.set(loaded_lists);
            }

            let db_for_pending = db_for_items.clone();
            db_for_items.load_all(move |mut loaded| {
                log_debug!("📦 Loaded {} items from IndexedDB", loaded.len());
                loaded.sort_by(|a, b| a.position.cmp(&b.position));
                if !loaded.is_empty() {
                    store.items.set(loaded);
                }

                db_for_pending.load_pending_mutations(move |mut mutations| {
                    for m in read_pending_journal() {
                        if !mutations.contains(&m) {
                            mutations.push(m);
                        }
                    }
                    Mutation::sort_by_dependency(&mut mutations);
                    if !mutations.is_empty() {
                        log_debug!(
                            "📦 Restored {} pending mutations from previous session",
                            mutations.len()
                        );
                        for m in &mutations {
                            store.apply_locally(m);
                            store.persist_entity(m);
                        }
                        store.stored_pending.set_value(mutations.clone());
                        store.pending_mutations.set(mutations);
                    } else {
                        log_debug!("ℹ️  No pending mutations to restore");
                    }
                    // The last session ended inside an undo window without the page being hidden first.
                    if let Some(id) = deferred_delete_read() {
                        store.delete_item(id);
                        deferred_delete_write(None);
                    }

                    let mut by_list = HashMap::new();
                    let mut flat = Vec::new();
                    for t in stored_tokens {
                        if let Ok(list_id) = Uuid::parse_str(&t.list_id) {
                            by_list.insert(list_id, t.token.clone());
                        }
                        flat.push(t.token);
                    }
                    log_debug!("🔑 Seeded {} token(s) from IndexedDB", flat.len());
                    for id in by_list.keys() {
                        store.drop_claim(*id);
                    }
                    store.tokens_by_list.set(by_list);
                    store.known_tokens.set(flat);
                    store.storage_ready.set_value(true);
                    store.initial_fetch();
                });
            });
        });
    }

    fn persist_entity(&self, mutation: &Mutation) {
        self.db.with_value(|db| match mutation {
            Mutation::ListAdd(list) => db.add_list(list.clone()),
            Mutation::ListUpdateName { id, .. } | Mutation::ListUpdatePosition { id, .. } => {
                if let Some(list) = self
                    .lists
                    .with_untracked(|lists| lists.iter().find(|l| l.id == *id).cloned())
                {
                    db.update_list(list);
                }
            }
            Mutation::ListDelete(id) => db.delete_list(*id),
            Mutation::ItemAdd(item) => {
                log_debug!("💾 Adding to DB: {}", item.title);
                db.add(item.clone());
            }
            Mutation::ItemUpdateTitle { id, .. }
            | Mutation::ItemSetComplete { id, .. }
            | Mutation::ItemUpdatePosition { id, .. }
            | Mutation::ItemUpdateNotes { id, .. } => {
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
        });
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
                | Mutation::ItemUpdateNotes { .. }
                | Mutation::ItemDelete { .. } => {
                    item_mutations.push(mutation);
                }
            }
        }

        // Both are applied in log order; stale updates are ignored by `apply_to_*` itself.
        self.lists.update(|lists| {
            for mutation in &list_mutations {
                mutation.apply_to_lists(lists);
            }
        });
        // The merged lists, not the payloads: a replayed ListAdd may carry an older name.
        let touched: HashSet<Uuid> = list_mutations.iter().map(|m| m.target_id()).collect();
        self.lists.with_untracked(|lists| {
            self.db.with_value(|db| {
                for id in touched {
                    match lists.iter().find(|l| l.id == id) {
                        Some(list) => db.update_list(list.clone()),
                        None => db.delete_list(id),
                    }
                }
            });
        });
        if !item_mutations.is_empty() {
            self.items.update(|items| {
                self.deleted_items.update_value(|deleted| {
                    for mutation in &item_mutations {
                        deleted.apply_from_server(mutation, items);
                    }
                });
            });
            let touched: HashSet<Uuid> = item_mutations.iter().map(|m| m.target_id()).collect();
            self.items.with_untracked(|items| {
                self.db.with_value(|db| {
                    for id in touched {
                        match items.iter().find(|i| i.id == id) {
                            Some(item) => db.update(item.clone()),
                            None => db.delete(id),
                        }
                    }
                });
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
            store_for_online.ws.request_reconnect();
            store_for_online.run_sync("network-online", SyncScope::AllKnownLists);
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

    fn run_sync(&self, label: &'static str, scope: SyncScope) {
        if !self.config.enable_server_sync.get_untracked() {
            return;
        }
        if !self.storage_ready.get_value() {
            log_debug!("⏳ {} sync skipped: IndexedDB not loaded yet", label);
            return;
        }
        if self.sync_in_flight.get_value() {
            log_debug!("⏳ {} sync skipped: a round is already in flight", label);
            if scope == SyncScope::AllKnownLists {
                self.full_round_owed.set_value(true);
            }
            return;
        }
        let scope = if self.full_round_owed.get_value() {
            SyncScope::AllKnownLists
        } else {
            scope
        };
        if scope == SyncScope::AllKnownLists {
            self.full_round_owed.set_value(false);
        }
        self.sync_in_flight.set_value(true);
        let store = *self;
        leptos::task::spawn_local(async move {
            store.sync_round(label, scope).await;
            store.sync_in_flight.set_value(false);
        });
    }

    async fn sync_round(&self, _label: &'static str, scope: SyncScope) {
        let mut pending = self.pending_mutations.get_untracked();
        Mutation::sort_by_dependency(&mut pending);
        let mut groups = group_by_list(pending);
        let targets = self.sync_targets(groups.keys().copied(), scope);
        if targets.is_empty() {
            return;
        }
        log_debug!(
            "🔄 {} sync: {} list(s), {} pending mutation(s)",
            _label,
            targets.len(),
            groups.values().map(|g| g.len()).sum::<usize>()
        );

        let device_id = self.device_id.with_value(|d| d.clone());

        for list_id in targets {
            let mut group = groups.remove(&list_id).unwrap_or_default();
            if group.is_empty() && scope == SyncScope::PendingOnly {
                continue;
            }

            let Some(token) = self.ensure_token(list_id).await else {
                continue;
            };

            if !group.is_empty() && self.holds_read_only(list_id) {
                // Queued before the list became read-only. Without a cursor the server sends a
                // snapshot, which undoes the changes locally.
                self.fail_mutations(&std::mem::take(&mut group), &SyncError::ReadOnly);
                self.forget_cursor(list_id);
            }

            let since = self.cursors.with_value(|c| c.get(&list_id).copied());
            let result = self.sync.sync_list(&token, group.clone(), since, &device_id).await;
            let token_replaced = self.tokens_by_list.with_untracked(|t| t.get(&list_id) != Some(&token));
            if token_replaced {
                log_debug!("⏭️  {} sync: list {} changed hands mid-round", _label, list_id);
                self.full_round_owed.set_value(true);
                continue;
            }
            match result {
                Ok(response) => {
                    self.observe_server_protocol(response.protocol);
                    if !group.is_empty() {
                        self.remove_from_pending(&group);
                        log_debug!(
                            "✅ {} sync: list {} flushed {} mutation(s)",
                            _label,
                            list_id,
                            group.len()
                        );
                    }
                    if let Some(snapshot) = response.snapshot {
                        log_debug!(
                            "📸 {} sync: list {} snapshot with {} item(s) (reset: {})",
                            _label,
                            list_id,
                            snapshot.items.len(),
                            response.reset
                        );
                        if response.reset {
                            // The server may have been restored from a backup that still has them.
                            self.deleted_items.update_value(|deleted| deleted.forget_list(list_id));
                        }
                        self.snapshot_cursors.update_value(|c| {
                            c.insert(list_id, response.cursor);
                        });
                        self.apply_snapshot(snapshot);
                    }
                    if !response.mutations.is_empty() {
                        log_debug!(
                            "📥 {} sync: list {} received {} mutation(s)",
                            _label,
                            list_id,
                            response.mutations.len()
                        );
                        self.apply_server_mutations(response.mutations);
                    }
                    self.cursors.update_value(|c| {
                        c.insert(list_id, response.cursor);
                    });
                    cursors_write(&self.cursors.get_value());
                }
                Err(SyncError::ListDeleted) => {
                    log_debug!(
                        "🗑️  {} sync: list {} was deleted on the server; dropping it",
                        _label,
                        list_id
                    );
                    self.forget_list(list_id);
                }
                Err(e) => {
                    log_debug!(
                        "❌ {} sync failed for list {}: {} (retriable: {})",
                        _label,
                        list_id,
                        e,
                        e.is_retriable()
                    );
                    if matches!(e, SyncError::TokenAuthenticationFailed { .. }) {
                        self.revoked_lists.update_value(|r| {
                            r.insert(list_id);
                        });
                    }
                    if matches!(e, SyncError::ReadOnly) {
                        self.remember_token(list_id, token, Permission::Read.as_str().to_string());
                        self.forget_cursor(list_id);
                        if !group.is_empty() {
                            self.full_round_owed.set_value(true);
                        }
                    }
                    if e.is_retriable() {
                        self.full_round_owed.set_value(true);
                    }
                    if !e.is_retriable() && !group.is_empty() {
                        self.fail_mutations(&group, &e);
                        log_debug!(
                            "⚠️  {} sync: moved {} mutation(s) for list {} to failed queue",
                            _label,
                            group.len(),
                            list_id
                        );
                    }
                }
            }
        }
    }

    /// Move mutations that can never sync out of the pending queue and report them to the user.
    fn fail_mutations(&self, group: &[Mutation], error: &SyncError) {
        self.failed_mutations
            .update(|failed| failed.extend(group.iter().map(|m| (m.clone(), error.clone()))));
        self.remove_from_pending(group);
    }

    /// Make the next sync of the list start from a snapshot.
    fn forget_cursor(&self, list_id: Uuid) {
        self.cursors.update_value(|c| {
            c.remove(&list_id);
        });
        cursors_write(&self.cursors.get_value());
    }

    /// Drop this device's copy of a list: its items, pending mutations, token and cursor.
    fn forget_list(&self, list_id: Uuid) {
        let removed_items: Vec<Uuid> = self
            .items
            .with_untracked(|items| items.iter().filter(|i| i.list_id == list_id).map(|i| i.id).collect());
        self.items.update(|items| items.retain(|i| i.list_id != list_id));
        self.lists.update(|lists| lists.retain(|l| l.id != list_id));
        self.pending_mutations.update(|pending| {
            pending.retain(|m| m.list_id() != list_id);
            self.persist_pending(pending);
        });
        let token = self.tokens_by_list.with_untracked(|t| t.get(&list_id).cloned());
        self.tokens_by_list.update(|t| {
            t.remove(&list_id);
        });
        if let Some(token) = token {
            self.known_tokens.update(|t| t.retain(|k| *k != token));
        }
        self.read_only_lists.update(|r| {
            r.remove(&list_id);
        });
        self.revoked_lists.update_value(|r| {
            r.remove(&list_id);
        });
        self.forget_cursor(list_id);
        self.drop_claim(list_id);
        if self.current_list_id.get_untracked() == list_id {
            self.current_list_id.set(Uuid::nil());
        }
        self.db.with_value(|db| {
            for id in removed_items {
                db.delete(id);
            }
            db.delete_list(list_id);
            db.delete_token(list_id);
        });
    }

    fn sync_targets(&self, lists_with_pending: impl Iterator<Item = Uuid>, scope: SyncScope) -> Vec<Uuid> {
        let revoked = self.revoked_lists.get_value();
        let mut targets: Vec<Uuid> = lists_with_pending.filter(|id| !revoked.contains(id)).collect();
        if scope == SyncScope::AllKnownLists {
            let with_token = self
                .tokens_by_list
                .with_untracked(|t| t.keys().copied().collect::<Vec<_>>());
            let local = self
                .lists
                .with_untracked(|l| l.iter().map(|l| l.id).collect::<Vec<_>>());
            for id in with_token.into_iter().chain(local) {
                if !targets.contains(&id) && !revoked.contains(&id) {
                    targets.push(id);
                }
            }
        }
        targets
    }

    fn remove_from_pending(&self, group: &[Mutation]) {
        self.pending_mutations.update(|pending| {
            pending.retain(|m| !group.contains(m));
            self.persist_pending(pending);
        });
    }

    async fn ensure_token(&self, list_id: Uuid) -> Option<String> {
        if let Some(token) = self.tokens_by_list.with_untracked(|t| t.get(&list_id).cloned()) {
            return Some(token);
        }
        if self.unclaimable_lists.with_value(|u| u.contains(&list_id)) {
            return None;
        }
        let list = self.list_from_state_or_pending_add(list_id)?;

        // Saved before the request: if the response is lost, the retry must present the same token.
        let token = claim_read(list_id)
            .or_else(|| self.claims.with_value(|c| c.get(&list_id).cloned()))
            .unwrap_or_else(|| {
                let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
                claim_write(list_id, &token);
                token
            });
        // Kept in memory too, for a browser that refuses to store it.
        self.claims.update_value(|c| {
            c.insert(list_id, token.clone());
        });

        log_debug!("🪪 Registering list {} with the server", list_id);
        match self.sync.register_list(&list, &token).await {
            Ok(()) => {
                // The claim stays until the token is seen in IndexedDB: that write may not finish.
                self.remember_token(list_id, token.clone(), "write".to_string());
                Some(token)
            }
            Err(SyncError::ListDeleted) => {
                self.forget_list(list_id);
                None
            }
            Err(e) => {
                if list_already_claimed(&e) {
                    log_debug!("🔒 List {} belongs to another device; not ours to claim", list_id);
                    self.unclaimable_lists.update_value(|u| {
                        u.insert(list_id);
                    });
                    // Edits could never sync, so do not offer any.
                    self.read_only_lists.update(|r| {
                        r.insert(list_id);
                    });
                } else if matches!(e, SyncError::TokenAuthenticationFailed { .. }) {
                    self.revoked_lists.update_value(|r| {
                        r.insert(list_id);
                    });
                } else {
                    log_debug!("⚠️  Could not register list {}: {}", list_id, e);
                }
                None
            }
        }
    }

    fn drop_claim(&self, list_id: Uuid) {
        self.claims.update_value(|c| {
            c.remove(&list_id);
        });
        if let Some(storage) = local_storage() {
            let _ = storage.remove_item(&claim_key(list_id));
        }
    }

    fn list_from_state_or_pending_add(&self, list_id: Uuid) -> Option<List> {
        self.lists
            .with_untracked(|lists| lists.iter().find(|l| l.id == list_id).cloned())
            .or_else(|| {
                self.pending_mutations.with_untracked(|pending| {
                    pending.iter().find_map(|m| match m {
                        Mutation::ListAdd(l) if l.id == list_id => Some(l.clone()),
                        _ => None,
                    })
                })
            })
    }

    fn remember_token(&self, list_id: Uuid, token: String, permission: String) {
        self.read_only_lists.update(|r| {
            if is_read_permission(&permission) {
                r.insert(list_id);
            } else {
                r.remove(&list_id);
            }
        });
        let replaced = self
            .tokens_by_list
            .try_update(|t| t.insert(list_id, token.clone()))
            .flatten();
        if replaced.as_ref() != Some(&token) {
            self.known_tokens.update(|t| {
                t.retain(|k| Some(k) != replaced.as_ref());
                t.push(token.clone());
            });
        }
        self.db.with_value(|db| db.save_token(list_id, token, permission));
    }

    fn initial_fetch(&self) {
        if !self.config.enable_server_sync.get_untracked() {
            log_debug!("⏸️  Server sync disabled, skipping initial fetch");
            return;
        }
        self.run_sync("startup", SyncScope::AllKnownLists);
    }

    /// Merge the server's current state for one list: LWW per item field, and drop local items of
    /// that list the server no longer has unless a pending mutation still references them.
    /// A read-only list has no local edits worth keeping, so the snapshot replaces it.
    fn apply_snapshot(&self, mut snapshot: shared::Snapshot) {
        let list_id = snapshot.list.id;
        self.deleted_items
            .with_value(|deleted| snapshot.items.retain(|item| !deleted.contains(item)));
        let read_only = self.holds_read_only(list_id);
        let mut local_lists = self.lists.get_untracked();
        if read_only {
            local_lists.retain(|l| l.id != list_id);
        }
        let merged_lists = shared::merge_lists_lww(local_lists, vec![snapshot.list]);
        if let Some(list) = merged_lists.iter().find(|l| l.id == list_id) {
            self.db.with_value(|db| db.update_list(list.clone()));
        }
        self.lists.set(merged_lists);

        let pending_targets: HashSet<Uuid> = self
            .pending_mutations
            .with_untracked(|pending| pending.iter().map(|m| m.target_id()).collect());
        let server_ids: HashSet<Uuid> = snapshot.items.iter().map(|i| i.id).collect();
        let (kept, dropped): (Vec<Item>, Vec<Item>) = self.items.with_untracked(|local| {
            local.iter().cloned().partition(|item| {
                item.list_id != list_id
                    || (!read_only && (server_ids.contains(&item.id) || pending_targets.contains(&item.id)))
            })
        });
        let merged_items = shared::merge_items_lww(kept, snapshot.items);
        self.db.with_value(|db| {
            for item in dropped.iter().filter(|i| !server_ids.contains(&i.id)) {
                db.delete(item.id);
            }
            for item in merged_items.iter().filter(|i| i.list_id == list_id) {
                db.update(item.clone());
            }
        });
        self.items.set(merged_items);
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
                store.run_sync("ws-reconnect", SyncScope::AllKnownLists);
            }
        });
    }

    /// Watch the WebSocket resync signal and fire an HTTP sync whenever the server
    /// reports a broadcast channel overflow (ResyncRequired message).
    /// Compare the server's protocol with this build's. A newer server means the cached
    /// client is stale: refresh the service worker and reload once; if the reload did not
    /// help (still stale), leave the update banner up for a manual reload.
    fn observe_server_protocol(&self, server: u32) {
        if shared::check_protocol(shared::PROTOCOL_VERSION, server) != shared::ProtocolCheck::ClientOutdated {
            return;
        }
        if self.newer_server_protocol.get_untracked().is_some() {
            return;
        }
        log_debug!(
            "⬆️  Server protocol {} is newer than this client's {}",
            server,
            shared::PROTOCOL_VERSION
        );
        self.newer_server_protocol.set(Some(server));
        if reload_already_attempted_for(server) {
            return;
        }
        remember_reload_attempt(server);
        leptos::task::spawn_local(async move {
            refresh_service_worker().await;
            gloo_timers::future::TimeoutFuture::new(1_000).await;
            if let Some(window) = web_sys::window() {
                let _ = window.location().reload();
            }
        });
    }

    fn setup_server_protocol_watch(&self) {
        let ws_protocol = self.ws.server_protocol_signal();
        let store = *self;
        Effect::new(move || {
            if let Some(server) = ws_protocol.get() {
                store.observe_server_protocol(server);
            }
        });
    }

    /// `Some(server_protocol)` while the server speaks a newer protocol than this build.
    pub fn newer_server_protocol(&self) -> ReadSignal<Option<u32>> {
        self.newer_server_protocol.read_only()
    }

    fn setup_ws_resync_handler(&self) {
        let resync_signal = self.ws.resync_signal();
        let gap_detected = self.gap_detected;
        let store = *self;

        Effect::new(move || {
            let missed = resync_signal.get();
            let gaps = gap_detected.get();
            if missed > 0 || gaps > 0 {
                log_debug!(
                    "📡 Catching up over HTTP (broadcast overflow: {}, sequence gaps: {})",
                    missed,
                    gaps
                );
                store.run_sync("ws-catch-up", SyncScope::AllKnownLists);
            }
        });
    }

    fn start_periodic_sync(&self) {
        let store_copy = *self;
        let sync_interval = self.config.sync_interval_ms;

        leptos::task::spawn_local(async move {
            let mut rounds_offline = 0;
            loop {
                gloo_timers::future::TimeoutFuture::new(sync_interval).await;
                // Without a socket nothing else brings in other people's edits. That is one request per
                // list, so not every round: the server limits requests per address.
                let scope = if store_copy.ws.connected_signal().get_untracked() {
                    rounds_offline = 0;
                    SyncScope::PendingOnly
                } else {
                    rounds_offline += 1;
                    if rounds_offline % 4 == 1 {
                        SyncScope::AllKnownLists
                    } else {
                        SyncScope::PendingOnly
                    }
                };
                store_copy.run_sync("periodic", scope);
            }
        });
    }

    /// The items to show: all of them except one whose deletion can still be undone.
    pub fn items(&self) -> Memo<Vec<Item>> {
        self.shown_items
    }

    /// Get the app config
    pub fn config(&self) -> AppConfig {
        self.config
    }

    /// Get the network online status signal
    pub fn is_online(&self) -> RwSignal<bool> {
        self.network_online
    }

    /// True while the WebSocket TCP connection is up (Auth sent; AuthAck may or may not have arrived).
    pub fn ws_connected_signal(&self) -> ReadSignal<bool> {
        self.ws.connected_signal()
    }

    /// True once the server sends AuthAck with ≥1 subscribed list; false while disconnected.
    pub fn ws_authenticated_signal(&self) -> ReadSignal<bool> {
        self.ws.authenticated_signal()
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
            self.pending_mutations
                .with_untracked(|pending| self.persist_pending(pending));
        });
        log_debug!("♻️  Moved failed mutations back to pending queue for retry");
    }

    pub fn trigger_sync(&self) {
        self.run_sync("manual", SyncScope::AllKnownLists);
    }

    /// An `updated_at` newer than both the entity's current one and anything this device
    /// stamped before, even if the wall clock has gone backwards.
    fn stamp(&self, entity_updated_at: i64) -> i64 {
        let previous = self.last_stamp.get_value();
        let next = shared::next_updated_at(entity_updated_at.max(previous));
        self.last_stamp.set_value(next);
        next
    }

    fn item_updated_at(&self, id: Uuid) -> i64 {
        self.items
            .with_untracked(|items| items.iter().find(|i| i.id == id).map(|i| i.updated_at))
            .unwrap_or(0)
    }

    pub fn add_item(&self, title: String) {
        self.add_item_to_list(self.current_list_id.get(), title);
    }

    pub fn add_item_to_list(&self, list_id: Uuid, title: String) {
        let title = sanitize_text(&title);
        let position = self.items.with(|items| shared::next_item_position(items, list_id));

        let item = Item::new_with_timestamp(list_id, title, position, self.stamp(0));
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
        let title = sanitize_text(&title);
        let Some(list_id) = self.list_id_for_item(id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemUpdateTitle {
            id,
            list_id,
            title,
            updated_at: self.stamp(self.item_updated_at(id)),
        });
    }

    pub fn update_notes(&self, id: Uuid, notes: String) {
        let Some(list_id) = self.list_id_for_item(id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemUpdateNotes {
            id,
            list_id,
            notes: shared::sanitize_notes(&notes),
            updated_at: self.stamp(self.item_updated_at(id)),
        });
    }

    pub fn set_complete(&self, id: Uuid, completed: bool) {
        let Some(list_id) = self.list_id_for_item(id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemSetComplete {
            id,
            list_id,
            completed,
            updated_at: self.stamp(self.item_updated_at(id)),
        });
    }

    /// Helper to apply a position update to an item
    fn apply_position_update(&self, item_id: Uuid, position: String) {
        let Some(list_id) = self.list_id_for_item(item_id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemUpdatePosition {
            id: item_id,
            list_id,
            position,
            updated_at: self.stamp(self.item_updated_at(item_id)),
        });
    }

    /// Public method to update an item's position
    pub fn update_position(&self, item_id: Uuid, position: String) {
        self.apply_position_update(item_id, position);
    }

    pub fn delete_item(&self, id: Uuid) {
        // If the item is already gone locally, skip — the mutation would be a no-op.
        let Some(list_id) = self.list_id_for_item(id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemDelete { id, list_id });
    }

    /// Hide the item now and delete it once [`UNDO_WINDOW_MS`] has passed without
    /// [`Self::undo_delete`]. The `ItemDelete` is held back rather than undone by re-adding
    /// the item: the server refuses to add an item that was already deleted.
    ///
    /// Only the latest deletion can be undone; an earlier one still waiting goes through.
    pub fn delete_item_with_undo(&self, id: Uuid, neighbour: Option<Uuid>) {
        let Some(title) = self
            .items
            .with_untracked(|items| items.iter().find(|i| i.id == id).map(|i| i.title.clone()))
        else {
            return;
        };
        self.commit_deferred_delete();
        let serial = self.deferred_delete_serial.get_value() + 1;
        self.deferred_delete_serial.set_value(serial);
        self.deferred_delete.set(Some(DeferredDelete {
            id,
            title,
            neighbour,
            serial,
        }));
        deferred_delete_write(Some(id));
    }

    /// The deletion that can still be undone, if any.
    pub fn deferred_delete(&self) -> ReadSignal<Option<DeferredDelete>> {
        self.deferred_delete.read_only()
    }

    /// Whether someone else already deleted the item, so there is nothing left to undo.
    pub fn deferred_delete_is_moot(&self) -> bool {
        self.deferred_delete.with(|deferred| {
            deferred
                .as_ref()
                .is_some_and(|d| !self.items.with(|items| items.iter().any(|i| i.id == d.id)))
        })
    }

    /// Bring back the item hidden by [`Self::delete_item_with_undo`]; returns its id.
    pub fn undo_delete(&self) -> Option<Uuid> {
        let deferred = self.deferred_delete.get_untracked()?;
        self.deferred_delete.set(None);
        deferred_delete_write(None);
        Some(deferred.id)
    }

    /// Let the waiting deletion go through now.
    pub fn commit_deferred_delete(&self) {
        let Some(deferred) = self.deferred_delete.get_untracked() else {
            return;
        };
        self.delete_item(deferred.id);
        self.deferred_delete.set(None);
        deferred_delete_write(None);
    }

    /// A hidden page may never run again (a phone's browser is closed without notice), so
    /// send a waiting deletion as soon as the page is hidden.
    fn commit_deferred_delete_when_hidden(&self) {
        let store = *self;
        on_page_hidden(move || store.commit_deferred_delete());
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

    pub fn create_list(&self, name: String) {
        let name = sanitize_text(&name);
        let next_position = self.lists.with(|lists| {
            let last = lists.iter().map(|l| l.position.as_str()).max();
            shared::fractional::key_between(last, None).unwrap_or_else(|_| shared::fractional::first_key())
        });

        let list = List::new(name, next_position, false);

        log_debug!("Created list: {} (id: {})", list.name, list.id);

        self.apply_unified_mutation(Mutation::ListAdd(list));
        self.run_sync("create-list", SyncScope::PendingOnly);
    }

    /// Returns false if this device no longer has the list.
    pub fn rename_list(&self, id: Uuid, name: String) -> bool {
        let Some(updated_at) = self
            .lists
            .with_untracked(|lists| lists.iter().find(|l| l.id == id).map(|l| l.updated_at))
        else {
            return false;
        };
        self.apply_unified_mutation(Mutation::ListUpdateName {
            id,
            name: sanitize_text(&name),
            updated_at: self.stamp(updated_at),
        });
        true
    }

    /// Fetch the list's tokens (metadata only) for the access panel.
    pub fn list_tokens(
        &self,
        list_id: Uuid,
        callback: impl FnOnce(Result<Vec<crate::sync_service::TokenSummary>, String>) + 'static,
    ) {
        let store = *self;
        leptos::task::spawn_local(async move {
            let Some(token) = store.ensure_token(list_id).await else {
                callback(Err("Could not obtain a token for this list".to_string()));
                return;
            };
            callback(store.sync.list_tokens(list_id, &token).await.map_err(|e| e.to_string()));
        });
    }

    /// Revoke one of the list's tokens by id. Revoking this device's own token also marks the
    /// list revoked locally so it stops syncing.
    pub fn revoke_token_by_id(
        &self,
        list_id: Uuid,
        token_id: i64,
        is_current: bool,
        callback: impl FnOnce(Result<(), String>) + 'static,
    ) {
        let store = *self;
        leptos::task::spawn_local(async move {
            let Some(token) = store.ensure_token(list_id).await else {
                callback(Err("Could not obtain a token for this list".to_string()));
                return;
            };
            let result = store.sync.revoke_token_by_id(list_id, token_id, &token).await;
            if result.is_ok() && is_current {
                store.revoked_lists.update_value(|r| {
                    r.insert(list_id);
                });
            }
            callback(result.map_err(|e| e.to_string()));
        });
    }

    /// Mint a share token for the list with `permission` ("read" or "write") that expires
    /// `expires_in_ms` from now, or never when `None`; the callback receives the raw token.
    pub fn mint_share_token(
        &self,
        list_id: Uuid,
        permission: &'static str,
        expires_in_ms: Option<i64>,
        callback: impl FnOnce(Result<String, String>) + 'static,
    ) {
        let store = *self;
        leptos::task::spawn_local(async move {
            let Some(existing) = store.ensure_token(list_id).await else {
                callback(Err("Could not obtain a token for this list".to_string()));
                return;
            };
            let expires_at = expires_in_ms.map(|ms| shared::current_timestamp_ms() + ms);
            let result = store
                .sync
                .mint_share_token(list_id, &existing, permission, expires_at)
                .await
                .map(|r| r.token)
                .map_err(|e| e.to_string());
            callback(result);
        });
    }

    /// Accept a share link. A valid token this device already holds for the list is kept
    /// unless the link grants more, so opening a read link never costs write access.
    pub fn import_token(&self, list_id: Uuid, token: String, permission: String, expires_at: Option<i64>) {
        let store = *self;
        leptos::task::spawn_local(async move {
            while !store.storage_ready.get_value() {
                gloo_timers::future::TimeoutFuture::new(50).await;
            }
            // Another tab may have stored a better token since this one loaded.
            let (tx, rx) = futures::channel::oneshot::channel();
            store.db.with_value(|db| {
                db.load_token(list_id, move |stored| {
                    let _ = tx.send(stored);
                });
            });
            if let Ok(Some(stored)) = rx.await {
                store.remember_token(list_id, stored.token, stored.permission);
            }
            let held = match store.tokens_by_list.with_untracked(|t| t.get(&list_id).cloned()) {
                Some(held) => match store.sync.token_info(&held).await {
                    Ok(info) => Some((is_read_permission(&info.permission), info.expires_at)),
                    Err(SyncError::TokenAuthenticationFailed { .. } | SyncError::ListDeleted) => None,
                    Err(_) => Some((store.holds_read_only(list_id), None)),
                },
                None => None,
            };
            let offered = (is_read_permission(&permission), expires_at);
            if held.is_none_or(|held| grants_more(offered, held)) {
                store.remember_token(list_id, token, permission);
                store.forget_cursor(list_id);
            }
            store.revoked_lists.update_value(|r| {
                r.remove(&list_id);
            });
            store.run_sync("join", SyncScope::AllKnownLists);
        });
    }

    /// Delete a list for everyone (cannot delete default list). A read-only list is only
    /// removed from this device, since its holder may not delete it.
    pub fn delete_list(&self, list_id: Uuid) {
        if self.holds_read_only(list_id) {
            self.forget_list(list_id);
            return;
        }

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
                    | Mutation::ItemUpdatePosition { id, .. }
                    | Mutation::ItemUpdateNotes { id, .. } => {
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
            self.pending_mutations
                .with_untracked(|mutations| self.persist_pending(mutations));
        }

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncScope {
    PendingOnly,
    AllKnownLists,
}

fn is_read_permission(permission: &str) -> bool {
    permission.parse() == Ok(Permission::Read)
}

/// Whether token `a` is worth replacing token `b` with; each is `(read_only, expires_at)`.
/// Write beats read, then the later expiry wins, `None` meaning never.
fn grants_more(a: (bool, Option<i64>), b: (bool, Option<i64>)) -> bool {
    let rank = |(read_only, expires_at): (bool, Option<i64>)| (!read_only, expires_at.unwrap_or(i64::MAX));
    rank(a) > rank(b)
}

fn list_already_claimed(e: &SyncError) -> bool {
    matches!(e, SyncError::ClientError { status: 409, .. })
}

fn reconnect_ws_when_tokens_change(known_tokens: RwSignal<Vec<String>>, ws: WebSocketService) {
    let handshake_tokens = StoredValue::new(None::<Vec<String>>);
    Effect::new(move |_| {
        let current = known_tokens.get();
        let changed = handshake_tokens.with_value(|prev| prev.as_ref().is_some_and(|prev| *prev != current));
        handshake_tokens.set_value(Some(current));
        if changed {
            ws.request_reconnect();
        }
    });
}

const RELOAD_ATTEMPT_KEY: &str = "protocol_reload_attempted";

fn reload_already_attempted_for(server: u32) -> bool {
    web_sys::window()
        .and_then(|w| w.session_storage().ok().flatten())
        .and_then(|s| s.get_item(RELOAD_ATTEMPT_KEY).ok().flatten())
        .is_some_and(|v| v == server.to_string())
}

fn remember_reload_attempt(server: u32) {
    if let Some(storage) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
        let _ = storage.set_item(RELOAD_ATTEMPT_KEY, &server.to_string());
    }
}

/// Ask the service worker to check for a new version and give it a moment to install it.
async fn refresh_service_worker() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let container = window.navigator().service_worker();
    let Ok(registration) = wasm_bindgen_futures::JsFuture::from(container.get_registration()).await else {
        return;
    };
    let Ok(registration) = registration.dyn_into::<web_sys::ServiceWorkerRegistration>() else {
        return;
    };
    if let Ok(promise) = registration.update() {
        let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
    }
}

/// `v1` cursors can be higher than the list's numbering, which would hide edits.
const CURSORS_KEY: &str = "sync_cursors:v2";

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
}

fn cursors_read() -> HashMap<Uuid, i64> {
    local_storage()
        .and_then(|s| s.get_item(CURSORS_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn cursors_write(cursors: &HashMap<Uuid, i64>) {
    if let Some(storage) = local_storage()
        && let Ok(json) = serde_json::to_string(cursors)
    {
        let _ = storage.set_item(CURSORS_KEY, &json);
    }
}

const DEFERRED_DELETE_KEY: &str = "deferred_delete:v1";

fn deferred_delete_write(id: Option<Uuid>) {
    if let Some(storage) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
        let _ = match id {
            Some(id) => storage.set_item(DEFERRED_DELETE_KEY, &id.to_string()),
            None => storage.remove_item(DEFERRED_DELETE_KEY),
        };
    }
}

fn deferred_delete_read() -> Option<Uuid> {
    web_sys::window()
        .and_then(|w| w.session_storage().ok().flatten())
        .and_then(|s| s.get_item(DEFERRED_DELETE_KEY).ok().flatten())
        .and_then(|id| Uuid::parse_str(&id).ok())
}

/// Run `f` whenever the page is hidden or unloaded, until the current reactive owner is
/// cleaned up. This is the last point at which a page is guaranteed to run.
pub fn on_page_hidden(f: impl Fn() + Clone + 'static) {
    let on_visibility = {
        let f = f.clone();
        window_event_listener_untyped("visibilitychange", move |_| {
            if document().hidden() {
                f();
            }
        })
    };
    let on_pagehide = window_event_listener_untyped("pagehide", move |_| f());
    on_cleanup(move || {
        on_visibility.remove();
        on_pagehide.remove();
    });
}

/// One key per list, so two tabs registering lists cannot erase each other's.
fn claim_key(list_id: Uuid) -> String {
    format!("list_claim:v1:{list_id}")
}

fn claim_read(list_id: Uuid) -> Option<String> {
    local_storage()?.get_item(&claim_key(list_id)).ok().flatten()
}

fn claim_write(list_id: Uuid, token: &str) {
    if let Some(storage) = local_storage() {
        let _ = storage.set_item(&claim_key(list_id), token);
    }
}

const PENDING_JOURNAL_KEY: &str = "pending_mutations_journal:v1";

fn persist_pending(pending: &[Mutation], stored: StoredValue<Vec<Mutation>>, db: &DbService) {
    let before = stored.get_value();
    let removed: Vec<Mutation> = before.iter().filter(|m| !pending.contains(m)).cloned().collect();
    let added: Vec<Mutation> = pending.iter().filter(|m| !before.contains(m)).cloned().collect();
    stored.set_value(pending.to_vec());

    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten())
        && let Ok(json) = serde_json::to_string(&change_pending(read_pending_journal(), &removed, &added))
    {
        let _ = storage.set_item(PENDING_JOURNAL_KEY, &json);
    }
    db.change_pending_mutations(removed, added);
}

fn read_pending_journal() -> Vec<Mutation> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(PENDING_JOURNAL_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// Drop the pending mutation the server just confirmed. A newer edit of the same kind to the
/// same target is still unconfirmed and must stay queued.
fn confirm_pending(pending: &mut Vec<Mutation>, confirmed: &Mutation) {
    pending.retain(|m| !confirmed.settles(m));
}

fn group_by_list(mutations: Vec<Mutation>) -> BTreeMap<Uuid, Vec<Mutation>> {
    let mut groups: BTreeMap<Uuid, Vec<Mutation>> = BTreeMap::new();
    for m in mutations {
        groups.entry(m.list_id()).or_default().push(m);
    }
    groups
}

fn sanitize_text(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .take(shared::MAX_TEXT_LEN)
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::db_service::change_pending;
    use shared::{Item, Mutation};
    use uuid::Uuid;

    #[test]
    fn a_late_echo_neither_undoes_nor_dequeues_a_newer_local_edit() {
        let list_id = Uuid::now_v7();
        let id = Uuid::now_v7();
        let set_complete = |completed, updated_at| Mutation::ItemSetComplete {
            id,
            list_id,
            completed,
            updated_at,
        };
        let (earlier, later) = (set_complete(true, 10), set_complete(false, 20));
        let edited = Item {
            id,
            ..Item::new_with_timestamp(list_id, "Milk", "a0", 20)
        };
        let mut items = vec![edited.clone()];
        earlier.apply_to_items(&mut items);
        assert_eq!(items, vec![edited]);
        set_complete(true, 30).apply_to_items(&mut items);
        assert!(items[0].completed);

        let mut pending = vec![later.clone()];
        super::confirm_pending(&mut pending, &earlier);
        assert_eq!(pending, vec![later.clone()]);
        super::confirm_pending(&mut pending, &later);
        assert!(pending.is_empty());
    }

    #[test]
    fn a_late_add_does_not_undo_a_deletion_the_server_confirmed() {
        let add = |list, title| Mutation::ItemAdd(Item::new(list, title, "a0"));
        let list_id = Uuid::now_v7();
        let gone = add(list_id, "gone");
        let id = gone.target_id();
        let mut deleted = super::DeletedItems::default();
        let mut items = vec![];
        for m in [&gone, &Mutation::ItemDelete { id, list_id }, &gone] {
            deleted.apply_from_server(m, &mut items);
        }
        assert!(items.is_empty());

        let elsewhere = Item {
            id,
            ..Item::new(Uuid::now_v7(), "elsewhere", "a0")
        };
        deleted.apply_from_server(&Mutation::ItemAdd(elsewhere), &mut items);
        assert_eq!(items.len(), 1, "the id only counts in its own list");

        items.clear();
        deleted.forget_list(list_id);
        deleted.apply_from_server(&gone, &mut items);
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn changing_the_stored_queue_keeps_what_other_tabs_put_there() {
        let list = Uuid::new_v4();
        let [ours, theirs, new] = ["ours", "theirs", "new"].map(|t| Mutation::ItemAdd(Item::new(list, t, "a0")));
        let stored = vec![ours.clone(), theirs.clone()];
        assert_eq!(
            change_pending(stored, &[ours], std::slice::from_ref(&new)),
            [theirs, new]
        );
    }

    #[test]
    fn test_group_by_list_keeps_order_within_a_list() {
        let list_a = Uuid::now_v7();
        let list_b = Uuid::now_v7();
        let a1 = Mutation::ItemAdd(Item::new_with_timestamp(list_a, "a1", "a0", 1));
        let b1 = Mutation::ItemAdd(Item::new_with_timestamp(list_b, "b1", "a0", 1));
        let a2 = Mutation::ItemAdd(Item::new_with_timestamp(list_a, "a2", "a1", 2));
        let groups = super::group_by_list(vec![a1.clone(), b1.clone(), a2.clone()]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[&list_a], vec![a1, a2]);
        assert_eq!(groups[&list_b], vec![b1]);
    }

    #[test]
    fn test_group_by_list_uses_list_id_for_every_variant() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();
        let groups = super::group_by_list(vec![
            Mutation::ListUpdateName {
                id: list_id,
                name: "n".into(),
                updated_at: 1,
            },
            Mutation::ItemDelete { id: item_id, list_id },
            Mutation::ListDelete(list_id),
        ]);
        assert_eq!(groups.len(), 1, "list and item mutations for one list share a group");
        assert_eq!(groups[&list_id].len(), 3);
    }

    #[test]
    fn test_grants_more_prefers_write_then_later_expiry() {
        use super::grants_more;
        let (read, write) = (true, false);
        assert!(grants_more((write, Some(1)), (read, None)));
        assert!(!grants_more((read, None), (write, Some(1))));
        assert!(!grants_more((write, Some(1)), (write, None)));
        assert!(grants_more((read, Some(2)), (read, Some(1))));
        assert!(!grants_more((write, None), (write, None)));
    }

    #[test]
    fn test_sanitize_text_truncates_and_strips_controls() {
        assert_eq!(super::sanitize_text("Buy\tmilk"), "Buy\tmilk");
        assert_eq!(super::sanitize_text("line\nbreak\u{7}"), "linebreak");
        let long = "x".repeat(shared::MAX_TEXT_LEN + 50);
        let out = super::sanitize_text(&long);
        assert_eq!(out.chars().count(), shared::MAX_TEXT_LEN);
        assert!(
            Mutation::ItemAdd(Item::new_with_timestamp(Uuid::now_v7(), out, "a0", 1))
                .validate()
                .is_ok()
        );
    }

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
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 100,
            field_times: shared::FieldTimes::all(100),
        })];

        // New mutation for same item (should replace the old one)
        let new_mutation = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Updated".to_string(),
            completed: true,
            position: "a1".to_string(),
            notes: String::new(),
            updated_at: 200,
            field_times: shared::FieldTimes::all(200),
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
                assert_eq!(item.position, "a1");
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
                position: "a0".to_string(),
                notes: String::new(),
                updated_at: 100,
                field_times: shared::FieldTimes::all(100),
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
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 100,
            field_times: shared::FieldTimes::all(100),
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
            position: "a1".to_string(),
            notes: String::new(),
            updated_at: 101,
            field_times: shared::FieldTimes::all(101),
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
            position: "a0".to_string(),
            updated_at: 100,
        }];

        let new_mutation = Mutation::ListUpdatePosition {
            id: list_id,
            position: "a4".to_string(),
            updated_at: 200,
        };

        pending.retain(|m: &Mutation| !m.equals_for_dedup(&new_mutation));
        pending.push(new_mutation);

        assert_eq!(pending.len(), 1, "ListUpdatePosition should dedup for same list id");
        match &pending[0] {
            Mutation::ListUpdatePosition { position, .. } => {
                assert_eq!(position, "a4")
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
                position: "a2".to_string(),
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
                position: "a0".to_string(),
                notes: String::new(),
                updated_at: now,
                field_times: shared::FieldTimes::all(now),
            }),
            Mutation::ListUpdatePosition {
                id: list_id,
                position: "a1".to_string(),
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
                position: "a0".to_string(),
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

        let list = List::new("Groceries", "a0", false);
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
            position: "a0".to_string(),
            is_default: false,
        };
        let item = Item {
            id: item_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: now,
            field_times: shared::FieldTimes::all(now),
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
            | Mutation::ItemUpdatePosition { id, .. }
            | Mutation::ItemUpdateNotes { id, .. } => items_snapshot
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
            | Mutation::ItemUpdatePosition { id, .. }
            | Mutation::ItemUpdateNotes { id, .. } => items_snapshot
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
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 100,
            field_times: shared::FieldTimes::all(100),
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item Modified".to_string(),
            completed: true,
            position: "a1".to_string(),
            notes: String::new(),
            updated_at: 200,
            field_times: shared::FieldTimes::all(200),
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
                position: "a0".to_string(),
                notes: String::new(),
                updated_at: 100,
                field_times: shared::FieldTimes::all(100),
            }),
            Mutation::ListAdd(List {
                id: list_id,
                name: "List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: "a0".to_string(),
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
            list_id,
            title: "Old Title".to_string(),
            updated_at: 1,
        }];

        let new_mutation = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "New Title".to_string(),
            updated_at: 2,
        };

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
