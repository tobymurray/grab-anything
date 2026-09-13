use crate::log_debug;
use futures::{StreamExt, channel::mpsc};
use indexed_db::{Database, Error as DbError, Factory};
use leptos::task::spawn_local;
use serde_wasm_bindgen;
use shared::{Item, List, Mutation};
use uuid::Uuid;
use web_sys::wasm_bindgen::JsValue;

/// Schema version; bumping it discards items, lists and the pending queue (positions became order keys at 6).
pub const DB_VERSION: u32 = 6;

/// Stored capability token with metadata
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct StoredToken {
    pub list_id: String, // UUID as string for IndexedDB key
    pub token: String,
    pub permission: String, // "read" or "write"
    pub created_at: i64,
}

/// Requests for the DB task
#[derive(Clone)]
pub enum DbRequest {
    Add(Item),
    Update(Item),
    Delete(Uuid),
    LoadAll(mpsc::UnboundedSender<Vec<Item>>),
    /// Save pending mutations to survive browser reload
    SavePendingMutations(Vec<Mutation>),
    /// Load pending mutations on startup
    LoadPendingMutations(mpsc::UnboundedSender<Vec<Mutation>>),
    /// Clear pending mutations after successful sync
    ClearPendingMutations,
    /// Add a single list to IndexedDB
    AddList(List),
    /// Update a single list in IndexedDB
    UpdateList(List),
    /// Delete a single list from IndexedDB
    DeleteList(Uuid),
    /// Save lists to IndexedDB
    SaveLists(Vec<List>),
    /// Load lists from IndexedDB
    LoadLists(mpsc::UnboundedSender<Vec<List>>),
    /// Save capability token for a list
    SaveToken(StoredToken),
    /// Load token for a specific list
    LoadToken(Uuid, mpsc::UnboundedSender<Option<StoredToken>>),
    /// Load every stored capability token (for WS auth handshake on startup)
    LoadAllTokens(mpsc::UnboundedSender<Vec<StoredToken>>),
    /// Delete token for a list (after revocation)
    DeleteToken(Uuid),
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
                    DbRequest::SavePendingMutations(mutations) => {
                        log_debug!("💾 Saving {} pending mutations to IndexedDB", mutations.len());
                        let _ = db
                            .transaction(&["pending_mutations"])
                            .rw()
                            .run(|tx| async move {
                                let js_val =
                                    serde_wasm_bindgen::to_value(&mutations).expect("Mutation serialization failed");
                                tx.object_store("pending_mutations")?
                                    .put_kv(&JsValue::from_str("pending"), &js_val)
                                    .await?;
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
                    DbRequest::ClearPendingMutations => {
                        log_debug!("🗑️  Clearing pending mutations from IndexedDB");
                        let _ = db
                            .transaction(&["pending_mutations"])
                            .rw()
                            .run(|tx| async move {
                                tx.object_store("pending_mutations")?
                                    .delete(&JsValue::from_str("pending"))
                                    .await?;
                                log_debug!("✅ Pending mutations cleared");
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
                    DbRequest::SaveLists(lists) => {
                        log_debug!("💾 Saving {} lists to IndexedDB", lists.len());
                        let _ = db
                            .transaction(&["lists"])
                            .rw()
                            .run(|tx| async move {
                                // Clear existing lists
                                tx.object_store("lists")?.clear().await?;

                                // Add all lists
                                for list in lists {
                                    let js_val =
                                        serde_wasm_bindgen::to_value(&list).expect("List serialization failed");
                                    tx.object_store("lists")?.add(&js_val).await?;
                                }
                                log_debug!("✅ Lists saved to IndexedDB");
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
                    DbRequest::SaveToken(stored_token) => {
                        log_debug!(
                            "🔑 Saving token for list {} (permission: {})",
                            stored_token.list_id,
                            stored_token.permission
                        );
                        let _ = db
                            .transaction(&["tokens"])
                            .rw()
                            .run(|tx| async move {
                                let js_val =
                                    serde_wasm_bindgen::to_value(&stored_token).expect("Token serialization failed");
                                tx.object_store("tokens")?.put(&js_val).await?;
                                log_debug!("✅ Token saved");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadToken(list_id, resp_tx) => {
                        log_debug!("🔍 Loading token for list {}", list_id);
                        let list_id_str = list_id.to_string();
                        let _list_id_clone = list_id;
                        match db
                            .transaction(&["tokens"])
                            .run(move |tx| async move {
                                let key = JsValue::from_str(&list_id_str);
                                let result = tx.object_store("tokens")?.get(&key).await;

                                match result {
                                    Ok(Some(js_val)) => match serde_wasm_bindgen::from_value::<StoredToken>(js_val) {
                                        Ok(token) => {
                                            log_debug!("✅ Token found for list {}", _list_id_clone);
                                            Ok(Some(token))
                                        }
                                        Err(_e) => {
                                            log_debug!("❌ Failed to deserialize token: {:?}", _e);
                                            Ok(None)
                                        }
                                    },
                                    Ok(None) => {
                                        log_debug!("ℹ️  No token found for list {}", _list_id_clone);
                                        Ok(None)
                                    }
                                    Err(_e) => {
                                        log_debug!("❌ Error loading token: {:?}", _e);
                                        Ok(None)
                                    }
                                }
                            })
                            .await
                        {
                            Ok(token) => {
                                let _ = resp_tx.unbounded_send(token);
                            }
                            Err(_e) => {
                                log_debug!("❌ Transaction error: {:?}", _e);
                                let _ = resp_tx.unbounded_send(None);
                            }
                        }
                    }
                    DbRequest::LoadAllTokens(resp_tx) => {
                        log_debug!("🔍 Loading all tokens from IndexedDB...");
                        match db
                            .transaction(&["tokens"])
                            .run(|tx| async move {
                                let entries = tx.object_store("tokens")?.get_all(None).await.unwrap_or_default();
                                let tokens: Vec<StoredToken> = entries
                                    .into_iter()
                                    .filter_map(|v| match serde_wasm_bindgen::from_value::<StoredToken>(v.clone()) {
                                        Ok(t) => Some(t),
                                        Err(_e) => {
                                            log_debug!("❌ Failed to deserialize token: {:?}", _e);
                                            None
                                        }
                                    })
                                    .collect();
                                log_debug!("📦 Loaded {} tokens from IndexedDB", tokens.len());
                                Ok::<Vec<StoredToken>, DbError<()>>(tokens)
                            })
                            .await
                        {
                            Ok(tokens) => {
                                let _ = resp_tx.unbounded_send(tokens);
                            }
                            Err(_e) => {
                                log_debug!("❌ Error loading all tokens: {:?}", _e);
                                let _ = resp_tx.unbounded_send(Vec::new());
                            }
                        }
                    }
                    DbRequest::DeleteToken(list_id) => {
                        log_debug!("🗑️  Deleting token for list {}", list_id);
                        let list_id_str = list_id.to_string();
                        let _ = db
                            .transaction(&["tokens"])
                            .rw()
                            .run(move |tx| async move {
                                let key = JsValue::from_str(&list_id_str);
                                tx.object_store("tokens")?.delete(&key).await?;
                                log_debug!("✅ Token deleted");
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

    /// Save pending mutations to IndexedDB (for offline persistence)
    pub fn save_pending_mutations(&self, mutations: Vec<Mutation>) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::SavePendingMutations(mutations));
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

    /// Clear pending mutations from IndexedDB after successful sync
    pub fn clear_pending_mutations(&self) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::ClearPendingMutations);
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

    /// Save lists to IndexedDB
    pub fn save_lists(&self, lists: Vec<List>) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::SaveLists(lists));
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

    /// Save capability token for a list
    pub fn save_token(&self, list_id: Uuid, token: String, permission: String) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let stored_token = StoredToken {
                list_id: list_id.to_string(),
                token,
                permission,
                created_at: shared::current_timestamp_ms(),
            };
            let _ = tx.unbounded_send(DbRequest::SaveToken(stored_token));
        });
    }

    /// Load capability token for a list
    pub fn load_token(&self, list_id: Uuid, callback: impl FnOnce(Option<StoredToken>) + 'static) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let (resp_tx, mut resp_rx) = mpsc::unbounded();
            let _ = tx.unbounded_send(DbRequest::LoadToken(list_id, resp_tx));
            if let Some(token) = resp_rx.next().await {
                callback(token);
            }
        });
    }

    /// Load every stored capability token. Used at startup to seed the WS auth
    /// handshake before opening the WebSocket.
    pub fn load_all_tokens(&self, callback: impl FnOnce(Vec<StoredToken>) + 'static) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let (resp_tx, mut resp_rx) = mpsc::unbounded();
            let _ = tx.unbounded_send(DbRequest::LoadAllTokens(resp_tx));
            if let Some(tokens) = resp_rx.next().await {
                callback(tokens);
            }
        });
    }

    /// Delete token for a list (after revocation)
    pub fn delete_token(&self, list_id: Uuid) {
        let tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.unbounded_send(DbRequest::DeleteToken(list_id));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stored_token_round_trips_via_json() {
        let token = StoredToken {
            list_id: "018f4e6b-0000-7000-8000-000000000001".to_string(),
            token: "super-secret-token".to_string(),
            permission: "write".to_string(),
            created_at: 1_700_000_000_000,
        };

        let json = serde_json::to_string(&token).expect("serialize StoredToken");
        let back: StoredToken = serde_json::from_str(&json).expect("deserialize StoredToken");

        assert_eq!(back.list_id, token.list_id);
        assert_eq!(back.token, token.token);
        assert_eq!(back.permission, token.permission);
        assert_eq!(back.created_at, token.created_at);
    }

    #[test]
    fn test_stored_token_read_permission_round_trips() {
        let token = StoredToken {
            list_id: "018f4e6b-0000-7000-8000-000000000002".to_string(),
            token: "read-only-token".to_string(),
            permission: "read".to_string(),
            created_at: 0,
        };

        let json = serde_json::to_string(&token).unwrap();
        let back: StoredToken = serde_json::from_str(&json).unwrap();
        assert_eq!(back.permission, "read");
    }

    #[test]
    fn test_db_request_token_variants_constructible() {
        use uuid::Uuid;

        let list_id = Uuid::new_v4();
        let token = StoredToken {
            list_id: list_id.to_string(),
            token: "tok".to_string(),
            permission: "write".to_string(),
            created_at: 42,
        };

        let save_req = DbRequest::SaveToken(token.clone());
        let delete_req = DbRequest::DeleteToken(list_id);

        assert!(matches!(save_req, DbRequest::SaveToken(_)));
        assert!(matches!(delete_req, DbRequest::DeleteToken(_)));

        match save_req {
            DbRequest::SaveToken(t) => {
                assert_eq!(t.list_id, list_id.to_string());
                assert_eq!(t.permission, "write");
            }
            _ => panic!("expected SaveToken"),
        }
    }
}
