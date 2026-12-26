use crate::{
    list_tokens::{HeldToken, ListTokens, TokenChange},
    log_debug,
};
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use indexed_db::{Database, Error as DbError, Factory};
use leptos::task::spawn_local;
use serde_wasm_bindgen;
use shared::{Item, List, Mutation, Permission};
use std::collections::HashMap;
use uuid::Uuid;
use web_sys::wasm_bindgen::JsValue;

/// Schema version; bumping it discards items, lists and the pending queue (positions became order keys at 6).
pub const DB_VERSION: u32 = 6;

/// The record of a list's tokens in the `tokens` store.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(from = "TokenRecord")]
struct StoredTokens {
    list_id: Uuid,
    tokens: ListTokens,
}

/// A record as it may be stored: before a list could have several tokens it held only one.
#[derive(serde::Deserialize)]
struct TokenRecord {
    list_id: Uuid,
    #[serde(default)]
    tokens: ListTokens,
    token: Option<String>,
    permission: Option<String>,
}

impl From<TokenRecord> for StoredTokens {
    fn from(record: TokenRecord) -> Self {
        let mut tokens = record.tokens;
        if let Some(token) = record.token {
            tokens.apply(TokenChange::Add(HeldToken {
                token,
                permission: record
                    .permission
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(Permission::Read),
                expires_at: None,
                rejected: false,
            }));
        }
        Self {
            list_id: record.list_id,
            tokens,
        }
    }
}

fn read_tokens(record: JsValue) -> Option<StoredTokens> {
    serde_wasm_bindgen::from_value(record)
        .inspect_err(|_e| log_debug!("❌ Failed to deserialize tokens: {:?}", _e))
        .ok()
}

/// The stored queue is shared by every open tab, so one tab may only take out what it put in or loaded.
pub fn change_pending(mut stored: Vec<Mutation>, removed: &[Mutation], added: &[Mutation]) -> Vec<Mutation> {
    stored.retain(|m| !removed.contains(m) && !added.contains(m));
    stored.extend_from_slice(added);
    stored
}

/// Requests for the DB task
pub enum DbRequest {
    Add(Item),
    Update(Item),
    Delete(Uuid),
    LoadAll(mpsc::UnboundedSender<Vec<Item>>),
    /// Change the stored queue of pending mutations, keeping what other tabs put there
    ChangePendingMutations {
        removed: Vec<Mutation>,
        added: Vec<Mutation>,
    },
    /// Load pending mutations on startup
    LoadPendingMutations(mpsc::UnboundedSender<Vec<Mutation>>),
    /// Add a single list to IndexedDB
    AddList(List),
    /// Update a single list in IndexedDB
    UpdateList(List),
    /// Delete a single list from IndexedDB
    DeleteList(Uuid),
    /// Load lists from IndexedDB
    LoadLists(mpsc::UnboundedSender<Vec<List>>),
    /// Change one of a list's stored tokens, keeping what other tabs did to the others
    ChangeTokens(Uuid, TokenChange),
    LoadTokens(Uuid, oneshot::Sender<ListTokens>),
    LoadAllTokens(oneshot::Sender<HashMap<Uuid, ListTokens>>),
    /// Delete all of a list's tokens
    DeleteTokens(Uuid),
}

#[derive(Clone)]
pub struct DbService {
    sender: mpsc::UnboundedSender<DbRequest>,
}

impl DbService {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let (tx, mut rx) = mpsc::unbounded::<DbRequest>();

        spawn_local(async move {
            log_debug!("🔧 Opening IndexedDB...");

            let factory = Factory::<()>::get().expect("IndexedDB not available in this browser context");

            let db: Database<()> = factory
                .open("database", DB_VERSION, |evt| async move {
                    log_debug!("🔨 Database upgrade triggered (old version: {})", evt.old_version());
                    let db = evt.database();

                    if evt.old_version() > 0 && evt.old_version() < DB_VERSION {
                        for name in ["store", "lists", "pending_mutations"] {
                            if db.object_store_names().iter().any(|n| n == name) {
                                let _ = db.delete_object_store(name);
                            }
                        }
                    }

                    // Create items store if it doesn't exist
                    if !db.object_store_names().iter().any(|name| name == "store") {
                        log_debug!("✨ Creating items store with 'id' key path");
                        db.build_object_store("store").key_path("id").create()?;
                        log_debug!("✅ Items store created");
                    }

                    // Create pending mutations store if it doesn't exist
                    if !db.object_store_names().iter().any(|name| name == "pending_mutations") {
                        log_debug!("✨ Creating pending_mutations store");
                        db.build_object_store("pending_mutations").create()?;
                        log_debug!("✅ Pending mutations store created");
                    }

                    // Create lists store if it doesn't exist
                    if !db.object_store_names().iter().any(|name| name == "lists") {
                        log_debug!("✨ Creating lists store with 'id' key path");
                        db.build_object_store("lists").key_path("id").create()?;
                        log_debug!("✅ Lists store created");
                    }

                    // Create tokens store if it doesn't exist (version 5+)
                    if !db.object_store_names().iter().any(|name| name == "tokens") {
                        log_debug!("✨ Creating tokens store with 'list_id' key path");
                        db.build_object_store("tokens").key_path("list_id").create()?;
                        log_debug!("✅ Tokens store created");
                    }

                    Ok::<(), DbError<()>>(())
                })
                .await
                .expect("Failed to open IndexedDB database");

            log_debug!("✅ DB opened successfully");

            while let Some(req) = rx.next().await {
                match req {
                    DbRequest::Add(item) => {
                        log_debug!("💾 Adding item: {:?} ({})", item.id, item.title);
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).expect("Item serialization failed");
                                log_debug!("📝 Serialized item for storage");
                                tx.object_store("store")?.add(&js_val).await?;
                                log_debug!("✅ Item added to IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Update(item) => {
                        log_debug!("📝 Updating item: {:?} ({})", item.id, item.title);
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).expect("Item serialization failed");
                                tx.object_store("store")?.put(&js_val).await?;
                                log_debug!("✅ Item updated in IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Delete(id) => {
                        log_debug!("🗑️  Deleting item: {:?}", id);
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(move |tx| async move {
                                tx.object_store("store")?
                                    .delete(&JsValue::from_str(&id.to_string()))
                                    .await?;
                                log_debug!("✅ Item deleted from IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadAll(resp_tx) => {
                        let _ = db
                            .transaction(&["store"])
                            .run(|tx| async move {
                                log_debug!("📖 Loading all items from IndexedDB...");

                                let entries = tx.object_store("store")?.get_all(None).await.unwrap_or_default();

                                log_debug!("📦 Raw entries count: {}", entries.len());

                                let items: Vec<Item> = entries
                                    .into_iter()
                                    .filter_map(|v| match serde_wasm_bindgen::from_value::<Item>(v.clone()) {
                                        Ok(item) => {
                                            log_debug!("✅ Loaded: {} (pos: {})", item.title, item.position);
                                            Some(item)
                                        }
                                        Err(_e) => {
                                            log_debug!("❌ Failed to deserialize: {:?}", _e);
                                            log_debug!("Failed value:");
                                            log_debug!("{:?}", v);
                                            None
                                        }
                                    })
                                    .collect();

                                log_debug!("📊 Total items successfully loaded: {}", items.len());

                                let _ = resp_tx.unbounded_send(items);
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::ChangePendingMutations { removed, added } => {
                        log_debug!("💾 Pending mutations: -{} +{}", removed.len(), added.len());
                        let _ = db
                            .transaction(&["pending_mutations"])
                            .rw()
                            .run(|tx| async move {
                                let store = tx.object_store("pending_mutations")?;
                                let key = JsValue::from_str("pending");
                                let stored = store
                                    .get(&key)
                                    .await?
                                    .and_then(|v| serde_wasm_bindgen::from_value(v).ok())
                                    .unwrap_or_default();
                                let mutations = change_pending(stored, &removed, &added);
                                let js_val =
                                    serde_wasm_bindgen::to_value(&mutations).expect("Mutation serialization failed");
                                store.put_kv(&key, &js_val).await?;
                                log_debug!("✅ Pending mutations saved");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadPendingMutations(resp_tx) => {
                        let _ = db
                            .transaction(&["pending_mutations"])
                            .run(|tx| async move {
                                log_debug!("📖 Loading pending mutations from IndexedDB...");

                                let result = tx
                                    .object_store("pending_mutations")?
                                    .get(&JsValue::from_str("pending"))
                                    .await;

                                let mutations = match result {
                                    Ok(Some(js_val)) => {
                                        // Try loading as unified Mutation first
                                        match serde_wasm_bindgen::from_value::<Vec<Mutation>>(js_val.clone()) {
                                            Ok(m) => {
                                                log_debug!("📦 Loaded {} pending mutations (unified format)", m.len());
                                                m
                                            }
                                            Err(_e) => {
                                                log_debug!("❌ Failed to deserialize pending mutations: {:?}", _e);
                                                Vec::new()
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        log_debug!("ℹ️  No pending mutations found");
                                        Vec::new()
                                    }
                                    Err(_e) => {
                                        log_debug!("❌ Error loading pending mutations: {:?}", _e);
                                        Vec::new()
                                    }
                                };

                                let _ = resp_tx.unbounded_send(mutations);
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::AddList(list) => {
                        log_debug!("💾 Adding list: {:?} ({})", list.id, list.name);
                        let _ = db
                            .transaction(&["lists"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&list).expect("List serialization failed");
                                tx.object_store("lists")?.put(&js_val).await?;
                                log_debug!("✅ List added to IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::UpdateList(list) => {
                        log_debug!("📝 Updating list: {:?} ({})", list.id, list.name);
                        let _ = db
                            .transaction(&["lists"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&list).expect("List serialization failed");
                                tx.object_store("lists")?.put(&js_val).await?;
                                log_debug!("✅ List updated in IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::DeleteList(id) => {
                        log_debug!("🗑️  Deleting list: {:?}", id);
                        let _ = db
                            .transaction(&["lists"])
                            .rw()
                            .run(move |tx| async move {
                                tx.object_store("lists")?
                                    .delete(&JsValue::from_str(&id.to_string()))
                                    .await?;
                                log_debug!("✅ List deleted from IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadLists(resp_tx) => {
                        log_debug!("🔍 LoadLists request received");
                        match db
                            .transaction(&["lists"])
                            .run(|tx| async move {
                                log_debug!("📖 Loading lists from IndexedDB...");

                                let entries = tx.object_store("lists")?.get_all(None).await.unwrap_or_default();

                                log_debug!("📦 Raw list entries count: {}", entries.len());

                                let lists: Vec<List> = entries
                                    .into_iter()
                                    .filter_map(|v| match serde_wasm_bindgen::from_value::<List>(v.clone()) {
                                        Ok(list) => {
                                            log_debug!("✅ Loaded list: {} (pos: {})", list.name, list.position);
                                            Some(list)
                                        }
                                        Err(_e) => {
                                            log_debug!("❌ Failed to deserialize list: {:?}", _e);
                                            None
                                        }
                                    })
                                    .collect();

                                log_debug!("📊 Total lists successfully loaded: {}", lists.len());
                                Ok::<Vec<List>, DbError<()>>(lists)
                            })
                            .await
                        {
                            Ok(lists) => {
                                log_debug!("✅ Sending {} lists to callback", lists.len());
                                let _ = resp_tx.unbounded_send(lists);
                            }
                            Err(_e) => {
                                log_debug!("❌ ERROR loading lists from IndexedDB: {:?}", _e);
                                // Send empty list so callback still fires
                                let _ = resp_tx.unbounded_send(Vec::new());
                            }
                        }
                    }
                    DbRequest::ChangeTokens(list_id, change) => {
                        let _ = db
                            .transaction(&["tokens"])
                            .rw()
                            .run(move |tx| async move {
                                let store = tx.object_store("tokens")?;
                                let stored = store.get(&JsValue::from_str(&list_id.to_string())).await?;
                                if stored.is_none() && matches!(change, TokenChange::Reject(_)) {
                                    // Another tab removed the list.
                                    return Ok(());
                                }
                                let mut tokens = stored.and_then(read_tokens).map(|r| r.tokens).unwrap_or_default();
                                tokens.apply(change);
                                let record = serde_wasm_bindgen::to_value(&StoredTokens { list_id, tokens })
                                    .expect("Token serialization failed");
                                store.put(&record).await?;
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadTokens(list_id, resp_tx) => {
                        let stored = db
                            .transaction(&["tokens"])
                            .run(move |tx| async move {
                                tx.object_store("tokens")?
                                    .get(&JsValue::from_str(&list_id.to_string()))
                                    .await
                            })
                            .await;
                        let record = stored.ok().flatten().and_then(read_tokens);
                        let _ = resp_tx.send(record.map(|r| r.tokens).unwrap_or_default());
                    }
                    DbRequest::LoadAllTokens(resp_tx) => {
                        let stored = db
                            .transaction(&["tokens"])
                            .run(|tx| async move { tx.object_store("tokens")?.get_all(None).await })
                            .await;
                        let records = stored.unwrap_or_default().into_iter().filter_map(read_tokens);
                        let _ = resp_tx.send(records.map(|r| (r.list_id, r.tokens)).collect());
                    }
                    DbRequest::DeleteTokens(list_id) => {
                        let _ = db
                            .transaction(&["tokens"])
                            .rw()
                            .run(move |tx| async move {
                                tx.object_store("tokens")?
                                    .delete(&JsValue::from_str(&list_id.to_string()))
                                    .await?;
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                }
            }
        });

        Self { sender: tx }
    }

    pub fn add(&self, item: Item) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::Add(item));
        });
    }

    pub fn update(&self, item: Item) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::Update(item));
        });
    }

    pub fn delete(&self, id: Uuid) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::Delete(id));
        });
    }

    pub fn load_all(&self, callback: impl FnOnce(Vec<Item>) + 'static) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let (resp_tx, mut resp_rx) = mpsc::unbounded();
            let _ = tx.unbounded_send(DbRequest::LoadAll(resp_tx));
            if let Some(items) = resp_rx.next().await {
                callback(items);
            }
        });
    }

    pub fn change_pending_mutations(&self, removed: Vec<Mutation>, added: Vec<Mutation>) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::ChangePendingMutations { removed, added });
        });
    }

    /// Load pending mutations from IndexedDB on startup
    pub fn load_pending_mutations(&self, callback: impl FnOnce(Vec<Mutation>) + 'static) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let (resp_tx, mut resp_rx) = mpsc::unbounded();
            let _ = tx.unbounded_send(DbRequest::LoadPendingMutations(resp_tx));
            if let Some(mutations) = resp_rx.next().await {
                callback(mutations);
            }
        });
    }

    /// Add a single list to IndexedDB
    pub fn add_list(&self, list: List) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::AddList(list));
        });
    }

    /// Update a single list in IndexedDB
    pub fn update_list(&self, list: List) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::UpdateList(list));
        });
    }

    /// Delete a single list from IndexedDB
    pub fn delete_list(&self, id: Uuid) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::DeleteList(id));
        });
    }

    /// Load lists from IndexedDB
    pub fn load_lists(&self, callback: impl FnOnce(Vec<List>) + 'static) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let (resp_tx, mut resp_rx) = mpsc::unbounded();
            let _ = tx.unbounded_send(DbRequest::LoadLists(resp_tx));
            if let Some(lists) = resp_rx.next().await {
                callback(lists);
            }
        });
    }

    pub fn change_tokens(&self, list_id: Uuid, change: TokenChange) {
        let _ = self.sender.unbounded_send(DbRequest::ChangeTokens(list_id, change));
    }

    pub async fn load_tokens(&self, list_id: Uuid) -> ListTokens {
        let (resp_tx, resp_rx) = oneshot::channel();
        let _ = self.sender.unbounded_send(DbRequest::LoadTokens(list_id, resp_tx));
        resp_rx.await.unwrap_or_default()
    }

    pub fn load_all_tokens(&self, callback: impl FnOnce(HashMap<Uuid, ListTokens>) + 'static) {
        let (resp_tx, resp_rx) = oneshot::channel();
        let _ = self.sender.unbounded_send(DbRequest::LoadAllTokens(resp_tx));
        spawn_local(async move {
            callback(resp_rx.await.unwrap_or_default());
        });
    }

    pub fn delete_tokens(&self, list_id: Uuid) {
        let _ = self.sender.unbounded_send(DbRequest::DeleteTokens(list_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: serde_json::Value) -> StoredTokens {
        serde_json::from_value(json).expect("deserialize StoredTokens")
    }

    #[test]
    fn stored_tokens_round_trip() {
        let mut tokens = ListTokens::default();
        for (token, permission, expires_at) in [
            ("r", Permission::Read, None),
            ("w", Permission::Write, Some(1_700_000_000_000)),
        ] {
            tokens.apply(TokenChange::Add(HeldToken {
                token: token.to_string(),
                permission,
                expires_at,
                rejected: false,
            }));
        }
        tokens.apply(TokenChange::Reject("w".to_string()));
        let list_id = Uuid::now_v7();
        let record = StoredTokens {
            list_id,
            tokens: tokens.clone(),
        };
        let back = parse(serde_json::to_value(&record).unwrap());
        assert_eq!((back.list_id, back.tokens), (list_id, tokens));
    }

    #[test]
    fn a_record_of_a_single_token_is_still_read() {
        for (permission, writable) in [("write", true), ("Write", true), ("read", false)] {
            let record = parse(serde_json::json!({
                "list_id": Uuid::now_v7(), "token": "t", "permission": permission, "created_at": 0
            }));
            assert_eq!(record.tokens.best().map(|t| t.token.as_str()), Some("t"));
            assert_eq!(record.tokens.can_write(), writable);
        }
    }
}
