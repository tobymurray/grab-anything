use crate::{
    list_tokens::{ListTokens, TokenChange},
    log_debug,
};
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use indexed_db::{Database, Error as DbError, Factory, ObjectStore};
use leptos::task::spawn_local;
use serde_wasm_bindgen;
use shared::{Item, List, Mutation};
use std::collections::HashMap;
use sync_core::{QueueChange, Save};
use uuid::Uuid;
use web_sys::wasm_bindgen::JsValue;

/// Bumping it discards everything this browser stored, including the tokens that are the only access to a list.
pub const DB_VERSION: u32 = 8;

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredTokens {
    list_id: Uuid,
    tokens: ListTokens,
}

fn read_tokens(record: JsValue) -> Option<StoredTokens> {
    serde_wasm_bindgen::from_value(record)
        .inspect_err(|_e| {
            log_debug!("❌ Failed to deserialize tokens: {:?}", _e);
        })
        .ok()
}

/// In `pending_mutations`: the ids of the latest saves of all tabs, to tell which were committed.
const RECENT_SAVES_KEY: &str = "recent_saves";
const RECENT_SAVES: usize = 20;

async fn recent_saves(pending: &ObjectStore<()>) -> Result<Vec<Uuid>, DbError<()>> {
    let stored = pending.get(&JsValue::from_str(RECENT_SAVES_KEY)).await?;
    Ok(stored
        .and_then(|v| serde_wasm_bindgen::from_value(v).ok())
        .unwrap_or_default())
}

/// Requests for the DB task
pub enum DbRequest {
    /// Save rows, and change the stored queue of pending mutations, keeping what other tabs put there
    Save(Save, QueueChange),
    LoadAll(mpsc::UnboundedSender<Vec<Item>>),
    /// Load pending mutations on startup
    LoadPendingMutations(mpsc::UnboundedSender<Vec<Mutation>>),
    /// Load lists from IndexedDB
    LoadLists(mpsc::UnboundedSender<Vec<List>>),
    ChangeTokens(Uuid, TokenChange),
    LoadTokens(Uuid, oneshot::Sender<ListTokens>),
    LoadAllTokens(oneshot::Sender<HashMap<Uuid, ListTokens>>),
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
                        for name in db.object_store_names() {
                            let _ = db.delete_object_store(&name);
                        }
                        // Its journal of pending changes would bring back lists that have no token now.
                        if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
                            let _ = storage.clear();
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
                    DbRequest::Save(save, queue) => {
                        log_debug!(
                            "💾 Saving {} lists, {} items; deleting {}; pending mutations: -{} +{}",
                            save.lists.len(),
                            save.items.len(),
                            save.gone.len(),
                            queue.removed.len(),
                            queue.added.len()
                        );
                        let (cursors, queue_change) = (save.cursors.clone(), queue.clone());
                        let save_id = Uuid::new_v4();
                        let saved = db
                            .transaction(&["lists", "store", "pending_mutations"])
                            .rw()
                            .run(move |tx| async move {
                                let (lists, items) = (tx.object_store("lists")?, tx.object_store("store")?);
                                if let Some(list_id) = save.whole_list {
                                    for row in items.get_all(None).await? {
                                        let Ok(item) = serde_wasm_bindgen::from_value::<Item>(row) else {
                                            continue;
                                        };
                                        if item.list_id == list_id {
                                            items.delete(&JsValue::from_str(&item.id.to_string())).await?;
                                        }
                                    }
                                }
                                for item in &save.items {
                                    let row = serde_wasm_bindgen::to_value(item).expect("Item serialization failed");
                                    items.put(&row).await?;
                                }
                                for list in &save.lists {
                                    let row = serde_wasm_bindgen::to_value(list).expect("List serialization failed");
                                    lists.put(&row).await?;
                                }
                                for id in &save.gone {
                                    let key = JsValue::from_str(&id.to_string());
                                    lists.delete(&key).await?;
                                    items.delete(&key).await?;
                                }
                                let pending = tx.object_store("pending_mutations")?;
                                if !queue.is_empty() {
                                    let key = JsValue::from_str("pending");
                                    let stored = pending
                                        .get(&key)
                                        .await?
                                        .and_then(|v| serde_wasm_bindgen::from_value(v).ok())
                                        .unwrap_or_default();
                                    let mutations = serde_wasm_bindgen::to_value(&queue.apply_to(stored))
                                        .expect("Mutation serialization failed");
                                    pending.put_kv(&key, &mutations).await?;
                                }
                                let mut recent = recent_saves(&pending).await?;
                                recent.push(save_id);
                                recent.drain(..recent.len().saturating_sub(RECENT_SAVES));
                                let recent = serde_wasm_bindgen::to_value(&recent).expect("Id serialization failed");
                                pending.put_kv(&JsValue::from_str(RECENT_SAVES_KEY), &recent).await?;
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                        // `run` returns before the commit, which can still fail; the next transaction waits for it.
                        let recent = db
                            .transaction(&["pending_mutations"])
                            .run(|tx| async move { recent_saves(&tx.object_store("pending_mutations")?).await })
                            .await;
                        if saved.is_ok() && recent.is_ok_and(|ids| ids.contains(&save_id)) {
                            crate::store::cursors_change(&cursors);
                            crate::store::journal_change(&queue_change);
                        }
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

    pub fn save(&self, save: Save, queue: QueueChange) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::Save(save, queue));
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
    use crate::list_tokens::HeldToken;
    use shared::Permission;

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
}
