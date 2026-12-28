use crate::log_debug;
use crate::{
    config::AppConfig,
    db_service::DbService,
    device_id,
    list_tokens::{HeldToken, ListTokens, TokenChange},
    sync_service::{SyncError, SyncService},
    ws_service::WebSocketService,
};
use leptos::prelude::*;
use shared::{Item, ItemField, List, ListField, Mutation, Permission};
use std::collections::{HashMap, VecDeque};
use sync_core::{Access, CursorChange, Cursors, Effects, QueueChange, Refusal, Scope, Stored, SyncCore, lower_cursors};
use uuid::Uuid;
use wasm_bindgen::JsCast;

/// What the UI reads and calls: feeds events to [`SyncCore`], mirrors its state into signals and
/// carries out the [`Effects`].
#[derive(Clone, Copy)]
pub struct ItemStore {
    core: StoredValue<SyncCore>,
    /// Copies of the core's state; only [`Self::perform`] writes them.
    pub items: RwSignal<Vec<Item>>,
    pub lists: RwSignal<Vec<List>>,
    db: StoredValue<DbService>,
    sync: SyncService,
    ws: WebSocketService,
    /// Mutations that failed permanently (non-retriable errors)
    /// These need user intervention or special handling
    failed_mutations: RwSignal<Vec<(Mutation, SyncError)>>,
    config: AppConfig,
    network_online: RwSignal<bool>,
    current_list_id: RwSignal<Uuid>,
    /// Stable device identifier for mutation ordering
    device_id: StoredValue<String>,
    /// No entry means the list was made here and is not registered yet, so it may be edited; an entry
    /// without a usable token means it may be neither edited nor synced.
    tokens: RwSignal<HashMap<Uuid, ListTokens>>,
    /// First tokens generated for this device's lists, until they are safely in IndexedDB.
    claims: StoredValue<HashMap<Uuid, String>>,
    /// The server's protocol version when it is newer than this build's; drives the update banner.
    newer_server_protocol: RwSignal<Option<u32>>,
    shown_items: Memo<Vec<Item>>,
    /// A deletion the user can still undo. The item stays in `items`, hidden from
    /// `shown_items`, and no `ItemDelete` exists yet.
    deferred_delete: RwSignal<Option<DeferredDelete>>,
    deferred_delete_serial: StoredValue<u64>,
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

        let core = StoredValue::new(SyncCore::default());
        let tokens = RwSignal::new(HashMap::<Uuid, ListTokens>::new());

        // Create WebSocket service to handle real-time sync with unified mutations
        let this = StoredValue::new(None::<Self>);
        let ws = WebSocketService::new(
            move |mutation: Mutation, seq: i64| {
                if let Some(store) = this.get_value() {
                    if store.ws.is_subscribed(mutation.list_id()) {
                        store.feed(|core| core.announced(&mutation, seq));
                    } else {
                        // A server that does not check tokens subscribes nobody, and its sync answers count
                        // the changes of every list together, so `seq` says nothing about the cursor.
                        store.feed(|core| core.announced(&mutation, 0));
                        store.run_sync("ws-unnumbered", Scope::AllKnownLists);
                    }
                }
            },
            // Before the stored items are loaded, loading them would undo what the socket brings.
            move || {
                if !core.with_value(SyncCore::is_restored) {
                    return Vec::new();
                }
                tokens.with_untracked(|t| {
                    t.values()
                        .flat_map(ListTokens::usable)
                        .map(|t| t.token.clone())
                        .collect()
                })
            },
        );

        let deferred_delete = RwSignal::new(None::<DeferredDelete>);
        let shown_items = Memo::new(move |_| {
            let hidden = deferred_delete.with(|d| d.as_ref().map(|d| d.id));
            items.with(|items: &Vec<Item>| items.iter().filter(|i| Some(i.id) != hidden).cloned().collect())
        });

        // Initialize current_list_id from localStorage or fetch from backend
        let current_list_id = RwSignal::new(Self::get_cached_default_list_id());

        let store = Self {
            core,
            items,
            lists,
            db: db_stored,
            sync,
            ws,
            failed_mutations,
            config,
            network_online,
            current_list_id,
            device_id,
            tokens,
            claims: StoredValue::new(HashMap::new()),
            newer_server_protocol: RwSignal::new(None),
            shown_items,
            deferred_delete,
            deferred_delete_serial: StoredValue::new(0),
        };

        this.set_value(Some(store));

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

    /// Hand an event to the core and carry out what it asks for.
    fn feed(&self, event: impl FnOnce(&mut SyncCore) -> Effects) {
        if let Some(effects) = self.core.try_update_value(event) {
            self.perform(effects);
        }
    }

    fn perform(&self, effects: Effects) {
        if effects.lists_changed {
            self.lists.set(self.core.with_value(|c| c.lists().to_vec()));
        }
        if effects.items_changed {
            self.items.set(self.core.with_value(|c| c.items().to_vec()));
        }
        // Only adds: a change leaves the stored queue together with its outcome being stored.
        journal_update(|stored| effects.queue.add_to(stored));
        if !effects.save.is_empty() || !effects.queue.is_empty() {
            self.db.with_value(|db| db.save(effects.save, effects.queue));
        }
        if let Some(list_id) = effects.forgotten {
            self.drop_access(list_id);
        }
        if let Some(mutation) = effects.send {
            self.send_over_ws_if_subscribed(mutation);
        }
        if effects.catch_up {
            self.run_sync("ws-gap", Scope::AllKnownLists);
        }
    }

    pub fn apply_unified_mutation(&self, mutation: Mutation) {
        if self.holds_read_only(mutation.list_id()) {
            log_debug!("⛔ Rejected {} on a read-only list", mutation.mutation_type());
            // The list can become read-only while something typed is not saved yet.
            self.failed_mutations
                .update(|failed| failed.push((mutation, SyncError::ReadOnly)));
            return;
        }
        self.feed(|core| core.edit(mutation));
    }

    /// Whether this device may only read the list. Tracks, so the UI follows an upgrade.
    pub fn is_read_only(&self, list_id: Uuid) -> bool {
        self.tokens.with(|t| t.get(&list_id).is_some_and(|t| !t.can_write()))
    }

    /// Tracks.
    pub fn has_lost_access(&self, list_id: Uuid) -> bool {
        self.tokens
            .with(|t| t.get(&list_id).is_some_and(|t| t.best().is_none()))
    }

    fn holds_read_only(&self, list_id: Uuid) -> bool {
        untrack(|| self.is_read_only(list_id))
    }

    fn send_over_ws_if_subscribed(&self, mutation: Mutation) {
        if !self.ws.is_subscribed(mutation.list_id()) {
            log_debug!("⚠️  WebSocket not authenticated for this list - mutation waits for HTTP sync");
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
                for id in stored.keys() {
                    store.drop_claim(*id);
                }
                store.tokens.set(stored);
                store.restore_lists_and_items();
            });
        });
    }

    fn restore_lists_and_items(&self) {
        let store = *self;
        let db = self.db.with_value(|db| db.clone());
        let db_for_items = db.clone();
        let cursors_before = cursors_read();
        db.load_lists(move |lists| {
            let db_for_queue = db_for_items.clone();
            db_for_items.load_all(move |items| {
                db_for_queue.load_pending_mutations(move |mut queue| {
                    for m in journal_read() {
                        if !queue.contains(&m) {
                            queue.push(m);
                        }
                    }
                    log_debug!(
                        "📦 Loaded {} lists, {} items, {} queued changes",
                        lists.len(),
                        items.len(),
                        queue.len()
                    );
                    let with_access = store.tokens.with_untracked(|t| t.keys().copied().collect());
                    store.feed(|core| {
                        core.restore(Stored {
                            lists,
                            items,
                            queue,
                            cursors: lower_cursors(&cursors_before, &cursors_read()),
                            with_access,
                        })
                    });
                    store.pick_current_list();
                    // The last session ended inside an undo window without the page being hidden first.
                    if let Some(id) = deferred_delete_read() {
                        store.delete_item(id);
                        deferred_delete_write(None);
                    }

                    if store.tokens.with_untracked(|t| t.values().any(|t| t.best().is_some())) {
                        store.ws.request_reconnect();
                    }
                    store.initial_fetch();
                });
            });
        });
    }

    fn pick_current_list(&self) {
        let cached = Self::get_cached_default_list_id();
        let pick = self.core.with_value(|core| {
            let lists = core.lists();
            lists.iter().find(|l| l.id == cached).or(lists.first()).map(|l| l.id)
        });
        if let Some(id) = pick {
            self.current_list_id.set(id);
        }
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
            store_for_online.run_sync("network-online", Scope::AllKnownLists);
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

    fn run_sync(&self, label: &'static str, scope: Scope) {
        if !self.config.enable_server_sync.get_untracked() {
            return;
        }
        let access = self.access();
        let targets = self.core.try_update_value(|c| c.begin_round(scope, &access));
        let Some(targets) = targets.flatten() else {
            return;
        };
        let store = *self;
        leptos::task::spawn_local(async move {
            store.sync_round(label, targets).await;
            store.core.update_value(SyncCore::end_round);
        });
    }

    fn access(&self) -> Access {
        let now = shared::current_timestamp_ms();
        let mut access = Access::default();
        self.tokens.with_untracked(|tokens| {
            for (id, held) in tokens {
                match held.best() {
                    // The server decides whether a token has expired; asking it moves the list to its next one.
                    Some(_) if held.looks_expired(now) => access.doubtful.insert(*id),
                    Some(_) => access.usable.insert(*id),
                    None => access.lost.insert(*id),
                };
            }
        });
        access
    }

    async fn sync_round(&self, _label: &'static str, targets: Vec<Uuid>) {
        log_debug!("🔄 {} sync: {} list(s)", _label, targets.len());
        let device_id = self.device_id.with_value(|d| d.clone());

        let mut targets = VecDeque::from(targets);
        while let Some(list_id) = targets.pop_front() {
            let Some(token) = self.ensure_token(list_id).await else {
                continue;
            };

            let read_only = self.holds_read_only(list_id);
            let Some((request, effects)) = self.core.try_update_value(|c| c.request(list_id, read_only)) else {
                return;
            };
            self.report_failed(&effects, &SyncError::ReadOnly);
            self.perform(effects);

            let result = self
                .sync
                .sync_list(&token, request.mutations.clone(), request.since, &device_id)
                .await;
            let token_replaced = self.best_token(list_id).as_ref() != Some(&token);
            if token_replaced {
                log_debug!("⏭️  {} sync: list {} changed hands mid-round", _label, list_id);
                self.core.update_value(SyncCore::owe_full_round);
                continue;
            }
            if let Err(e) = &result {
                log_debug!("❌ {} sync failed for list {}: {}", _label, list_id, e);
                if self.reject_token(list_id, &token, e).await && self.best_token(list_id).is_some() {
                    targets.push_front(list_id);
                    continue;
                }
                if matches!(e, SyncError::ReadOnly) {
                    self.add_token(list_id, token, Permission::Read, None);
                }
            }
            let read_only = self.holds_read_only(list_id);
            let error = result.as_ref().err().cloned();
            if let Ok(response) = &result {
                self.observe_server_protocol(response.protocol);
            }
            let answer = result.map_err(|e| refusal(&e));
            let Some(effects) = self.core.try_update_value(|c| c.answered(request, answer, read_only)) else {
                return;
            };
            if let Some(error) = error {
                self.report_failed(&effects, &error);
            }
            self.perform(effects);
        }
    }

    fn report_failed(&self, effects: &Effects, error: &SyncError) {
        if !effects.failed.is_empty() {
            self.failed_mutations
                .update(|failed| failed.extend(effects.failed.iter().map(|m| (m.clone(), error.clone()))));
        }
    }

    fn forget_cursor(&self, list_id: Uuid) {
        self.feed(|core| core.forget_cursor(list_id));
    }

    fn forget_list(&self, list_id: Uuid) {
        self.feed(|core| core.forget_list(list_id));
    }

    /// Drop everything this device holds for reaching a list it no longer has.
    fn drop_access(&self, list_id: Uuid) {
        let held = self.tokens.try_update(|t| t.remove(&list_id)).flatten();
        if held.is_some_and(|t| t.best().is_some()) {
            self.ws.request_reconnect();
        }
        self.drop_claim(list_id);
        if self.current_list_id.get_untracked() == list_id {
            self.current_list_id.set(Uuid::nil());
        }
        self.db.with_value(|db| db.delete_tokens(list_id));
    }

    async fn ensure_token(&self, list_id: Uuid) -> Option<String> {
        if self.tokens.with_untracked(|t| t.contains_key(&list_id)) {
            return self.best_token(list_id);
        }
        let list = self.core.with_value(|core| core.list_to_register(list_id))?;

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
                self.add_token(list_id, token.clone(), Permission::Write, None);
                Some(token)
            }
            Err(SyncError::ListDeleted) => {
                self.forget_list(list_id);
                None
            }
            Err(e) => {
                if list_already_claimed(&e) || matches!(e, SyncError::TokenAuthenticationFailed { .. }) {
                    log_debug!("🔒 List {} is not ours to claim", list_id);
                    self.tokens.update(|t| {
                        t.entry(list_id).or_default();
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

    fn best_token(&self, list_id: Uuid) -> Option<String> {
        self.tokens
            .with_untracked(|t| t.get(&list_id)?.best().map(|t| t.token.clone()))
    }

    /// Reconnects the WebSocket if the list gains a token, since only the handshake presents them.
    fn update_tokens(&self, list_id: Uuid, change: impl FnOnce(&mut ListTokens)) {
        let gained = self.tokens.try_update(|tokens| {
            let held = tokens.entry(list_id).or_default();
            let before = held.clone();
            change(held);
            held.usable().any(|t| before.usable().all(|b| b.token != t.token))
        });
        if gained == Some(true) {
            self.ws.request_reconnect();
        }
    }

    fn add_token(&self, list_id: Uuid, token: String, permission: Permission, expires_at: Option<i64>) {
        let change = TokenChange::Add(HeldToken {
            token,
            permission,
            expires_at,
            rejected: false,
        });
        self.update_tokens(list_id, |held| held.apply(change.clone()));
        self.db.with_value(|db| db.change_tokens(list_id, change));
    }

    /// Stop using a token if `error` shows that the server refused it; the list's next best one
    /// takes over. Returns whether it was refused.
    async fn reject_token(&self, list_id: Uuid, token: &str, error: &SyncError) -> bool {
        let unrecognised = matches!(error, SyncError::TokenNotRecognised { .. });
        if !unrecognised && !matches!(error, SyncError::TokenAuthenticationFailed { .. }) {
            return false;
        }
        let stored = self.stored_tokens(list_id).await;
        if !self.tokens.with_untracked(|t| t.contains_key(&list_id)) {
            // Forgotten in the meantime; what was read from storage must not bring it back.
            return false;
        }
        self.update_tokens(list_id, |held| held.merge(stored));
        if unrecognised && !self.server_knows_another_token(list_id, token).await {
            return false;
        }
        let change = TokenChange::Reject(token.to_string());
        self.tokens.update(|t| {
            if let Some(held) = t.get_mut(&list_id) {
                held.apply(change.clone());
            }
        });
        self.db.with_value(|db| db.change_tokens(list_id, change));
        true
    }

    /// Tells a token that is gone for good from a server running with the wrong database.
    async fn server_knows_another_token(&self, list_id: Uuid, token: &str) -> bool {
        let others: Vec<String> = self.tokens.with_untracked(|t| {
            let usable = t.get(&list_id).into_iter().flat_map(ListTokens::usable);
            usable.map(|t| t.token.clone()).filter(|t| t != token).collect()
        });
        for other in others {
            if matches!(
                self.sync.token_info(&other).await,
                Ok(_) | Err(SyncError::TokenAuthenticationFailed { .. } | SyncError::ListDeleted)
            ) {
                return true;
            }
        }
        false
    }

    /// Includes tokens that other tabs added since this one loaded.
    async fn stored_tokens(&self, list_id: Uuid) -> ListTokens {
        let db = self.db.get_value();
        db.load_tokens(list_id).await
    }

    async fn with_token<T>(
        &self,
        list_id: Uuid,
        request: impl AsyncFn(&str) -> Result<T, SyncError>,
    ) -> Result<T, String> {
        let mut error = "Could not obtain a token for this list".to_string();
        while let Some(token) = self.ensure_token(list_id).await {
            match request(&token).await {
                Err(e) => {
                    error = e.to_string();
                    if !self.reject_token(list_id, &token, &e).await {
                        break;
                    }
                }
                Ok(value) => return Ok(value),
            }
        }
        Err(error)
    }

    fn initial_fetch(&self) {
        if !self.config.enable_server_sync.get_untracked() {
            log_debug!("⏸️  Server sync disabled, skipping initial fetch");
            return;
        }
        self.run_sync("startup", Scope::AllKnownLists);
    }

    /// Sync every list once the server has acknowledged a connection, which carries only the changes
    /// after that.
    fn setup_ws_reconnect_sync(&self) {
        let (connected, subscribed) = (self.ws.connected_signal(), self.ws.subscribed_signal());
        let store = *self;
        Effect::new(move || {
            subscribed.track();
            if connected.get_untracked() {
                store.run_sync("ws-reconnect", Scope::AllKnownLists);
            }
        });
        let acknowledged = self.ws.server_protocol_signal();
        Effect::new(move || {
            // A server that does not check tokens never acknowledges a connection.
            if connected.get() && acknowledged.get_untracked().is_none() {
                store.run_sync("ws-unacknowledged", Scope::AllKnownLists);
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
        let store = *self;

        Effect::new(move || {
            let missed = resync_signal.get();
            if missed > 0 {
                log_debug!("📡 Catching up over HTTP (broadcast overflow: {})", missed);
                store.run_sync("ws-catch-up", Scope::AllKnownLists);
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
                    Scope::PendingOnly
                } else {
                    rounds_offline += 1;
                    if rounds_offline % 4 == 1 {
                        Scope::AllKnownLists
                    } else {
                        Scope::PendingOnly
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
        let failed = self.failed_mutations.try_update(std::mem::take).unwrap_or_default();
        self.feed(|core| core.requeue(failed.into_iter().map(|(mutation, _error)| mutation)));
    }

    pub fn trigger_sync(&self) {
        self.run_sync("manual", Scope::AllKnownLists);
    }

    fn stamp(&self, id: Uuid) -> i64 {
        let now = shared::current_timestamp_ms();
        self.core.try_update_value(|c| c.stamp(id, now)).unwrap_or(now)
    }

    pub fn add_item(&self, title: String) {
        self.add_item_to_list(self.current_list_id.get(), title);
    }

    pub fn add_item_to_list(&self, list_id: Uuid, title: String) {
        let title = sanitize_text(&title);
        let position = self.items.with(|items| shared::next_item_position(items, list_id));

        let item = Item::new_with_timestamp(list_id, title, position, self.stamp(Uuid::nil()));
        self.apply_unified_mutation(Mutation::ItemAdd(item));
    }

    /// Resolve `list_id` for an item from the local snapshot, returning `None`
    /// if the item isn't in memory (in which case the caller should skip the
    /// mutation — it would be a no-op locally anyway).
    fn list_id_for_item(&self, id: Uuid) -> Option<Uuid> {
        self.items
            .with_untracked(|items| items.iter().find(|i| i.id == id).map(|i| i.list_id))
    }

    fn set_item_field(&self, id: Uuid, field: ItemField) {
        let Some(list_id) = self.list_id_for_item(id) else {
            return;
        };
        self.apply_unified_mutation(Mutation::ItemSet {
            id,
            list_id,
            field,
            updated_at: self.stamp(id),
        });
    }

    pub fn update_title(&self, id: Uuid, title: String) {
        self.set_item_field(id, ItemField::Title(sanitize_text(&title)));
    }

    pub fn update_notes(&self, id: Uuid, notes: String) {
        self.set_item_field(id, ItemField::Notes(shared::sanitize_notes(&notes)));
    }

    pub fn set_complete(&self, id: Uuid, completed: bool) {
        self.set_item_field(id, ItemField::Completed(completed));
    }

    /// Move the row at `old_idx` of `rows`, the items on screen in order, to `new_idx`. Returns
    /// whether it moved.
    pub fn move_row(&self, rows: &[Item], old_idx: usize, new_idx: usize) -> bool {
        let positions = self
            .items
            .with_untracked(|items| shared::calculate_reorder_positions(items, rows, old_idx, new_idx));
        let moved = !positions.is_empty();
        for (id, position) in positions {
            self.set_item_field(id, ItemField::Position(position));
        }
        moved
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
    /// the item: a deleted item cannot be added again.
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
        self.run_sync("create-list", Scope::PendingOnly);
    }

    /// Returns false if this device no longer has the list.
    pub fn rename_list(&self, id: Uuid, name: String) -> bool {
        if !self.lists.with_untracked(|lists| lists.iter().any(|l| l.id == id)) {
            return false;
        }
        self.apply_unified_mutation(Mutation::ListSet {
            id,
            field: ListField::Name(sanitize_text(&name)),
            updated_at: self.stamp(id),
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
            let result = store
                .with_token(list_id, async |token| store.sync.list_tokens(list_id, token).await)
                .await;
            callback(result);
        });
    }

    pub fn revoke_token_by_id(
        &self,
        list_id: Uuid,
        token_id: i64,
        is_current: bool,
        callback: impl FnOnce(Result<(), String>) + 'static,
    ) {
        let store = *self;
        leptos::task::spawn_local(async move {
            let result = store
                .with_token(list_id, async |token| {
                    store.sync.revoke_token_by_id(list_id, token_id, token).await
                })
                .await;
            if result.is_ok() && is_current {
                // The server's refusal makes the list move on to its next token.
                store.run_sync("revoked-own-token", Scope::AllKnownLists);
            }
            callback(result);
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
            let expires_at = expires_in_ms.map(|ms| shared::current_timestamp_ms() + ms);
            let result = store
                .with_token(list_id, async |token| {
                    store
                        .sync
                        .mint_share_token(list_id, token, permission, expires_at)
                        .await
                })
                .await;
            callback(result.map(|r| r.token));
        });
    }

    pub fn import_token(&self, list_id: Uuid, token: String, permission: String, expires_at: Option<i64>) {
        let store = *self;
        leptos::task::spawn_local(async move {
            while !store.core.with_value(SyncCore::is_restored) {
                gloo_timers::future::TimeoutFuture::new(50).await;
            }
            let stored = store.stored_tokens(list_id).await;
            store.update_tokens(list_id, |held| held.merge(stored));
            let permission = permission.parse().unwrap_or(Permission::Read);
            store.add_token(list_id, token, permission, expires_at);
            store.forget_cursor(list_id);
            store.run_sync("join", Scope::AllKnownLists);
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

        if self.current_list_id.get() == list_id
            && let Some(default_list) = self
                .lists
                .with(|lists| lists.iter().find(|l| l.is_default).map(|l| l.id))
        {
            self.current_list_id.set(default_list);
        }

        self.feed(|core| core.delete_list(list_id));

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

/// A sync of a list that the same request deleted is answered with [`SyncError::NotFound`].
fn refusal(e: &SyncError) -> Refusal {
    match e {
        SyncError::ListDeleted | SyncError::NotFound => Refusal::ListDeleted,
        SyncError::ReadOnly => Refusal::ReadOnly,
        SyncError::TokenNotRecognised { .. } => Refusal::NotRecognised,
        e if e.is_retriable() => Refusal::Retry,
        _ => Refusal::Final,
    }
}

fn list_already_claimed(e: &SyncError) -> bool {
    matches!(e, SyncError::ClientError { status: 409, .. })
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

fn cursors_read() -> Cursors {
    local_storage()
        .and_then(|s| s.get_item(CURSORS_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// Like [`journal_change`], leaves storage alone if nothing in it changes: another tab may write to
/// it between the read and the write.
pub(crate) fn cursors_change(changes: &[CursorChange]) {
    let stored = cursors_read();
    let mut cursors = stored.clone();
    for change in changes {
        change.apply_to(&mut cursors);
    }
    if cursors != stored
        && let Some(storage) = local_storage()
        && let Ok(json) = serde_json::to_string(&cursors)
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

fn journal_update(change: impl FnOnce(Vec<Mutation>) -> Vec<Mutation>) {
    let stored = journal_read();
    let queue = change(stored.clone());
    if queue != stored
        && let Some(storage) = local_storage()
        && let Ok(json) = serde_json::to_string(&queue)
    {
        let _ = storage.set_item(PENDING_JOURNAL_KEY, &json);
    }
}

pub(crate) fn journal_change(change: &QueueChange) {
    journal_update(|stored| change.apply_to(stored));
}

fn journal_read() -> Vec<Mutation> {
    local_storage()
        .and_then(|s| s.get_item(PENDING_JOURNAL_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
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
    use shared::{Item, Mutation};
    use uuid::Uuid;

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
}
