use futures::{StreamExt, channel::mpsc};
use indexed_db::{Database, Error as DbError, Factory};
use leptos::{logging::debug_log, task::spawn_local};
use serde_wasm_bindgen;
use shared::{Item, ItemMutation, List, Mutation};
use uuid::Uuid;
use web_sys::wasm_bindgen::JsValue;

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
    /// Save lists to IndexedDB
    SaveLists(Vec<List>),
    /// Load lists from IndexedDB
    LoadLists(mpsc::UnboundedSender<Vec<List>>),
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
            debug_log!("🔧 Opening IndexedDB...");

            let factory = Factory::<()>::get().unwrap();

            // Bump version to 4 to add lists object store
            let db: Database<()> = factory
                .open("database", 4, |evt| async move {
                    debug_log!(
                        "🔨 Database upgrade triggered (old version: {})",
                        evt.old_version()
                    );
                    let db = evt.database();

                    // Delete old store if it exists
                    if evt.old_version() > 0 && evt.old_version() < 3 {
                        debug_log!("🗑️  Deleting old object store");
                        if db.object_store_names().iter().any(|name| name == "store") {
                            let _ = db.delete_object_store("store");
                            debug_log!("✅ Old store deleted");
                        }
                    }

                    // Create items store if it doesn't exist
                    if !db.object_store_names().iter().any(|name| name == "store") {
                        debug_log!("✨ Creating items store with 'id' key path");
                        db.build_object_store("store").key_path("id").create()?;
                        debug_log!("✅ Items store created");
                    }

                    // Create pending mutations store if it doesn't exist
                    if !db
                        .object_store_names()
                        .iter()
                        .any(|name| name == "pending_mutations")
                    {
                        debug_log!("✨ Creating pending_mutations store");
                        db.build_object_store("pending_mutations").create()?;
                        debug_log!("✅ Pending mutations store created");
                    }

                    // Create lists store if it doesn't exist
                    if !db.object_store_names().iter().any(|name| name == "lists") {
                        debug_log!("✨ Creating lists store with 'id' key path");
                        db.build_object_store("lists").key_path("id").create()?;
                        debug_log!("✅ Lists store created");
                    }

                    Ok::<(), DbError<()>>(())
                })
                .await
                .unwrap();

            debug_log!("✅ DB opened successfully");

            while let Some(req) = rx.next().await {
                match req {
                    DbRequest::Add(item) => {
                        debug_log!("💾 Adding item: {:?} ({})", item.id, item.title);
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).unwrap();
                                debug_log!("📝 Serialized item for storage");
                                tx.object_store("store")?.add(&js_val).await?;
                                debug_log!("✅ Item added to IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Update(item) => {
                        debug_log!("📝 Updating item: {:?} ({})", item.id, item.title);
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).unwrap();
                                tx.object_store("store")?.put(&js_val).await?;
                                debug_log!("✅ Item updated in IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Delete(id) => {
                        debug_log!("🗑️  Deleting item: {:?}", id);
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(move |tx| async move {
                                tx.object_store("store")?
                                    .delete(&JsValue::from_str(&id.to_string()))
                                    .await?;
                                debug_log!("✅ Item deleted from IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadAll(resp_tx) => {
                        let _ = db
                            .transaction(&["store"])
                            .run(|tx| async move {
                                debug_log!("📖 Loading all items from IndexedDB...");

                                let entries = tx
                                    .object_store("store")?
                                    .get_all(None)
                                    .await
                                    .unwrap_or_default();

                                debug_log!("📦 Raw entries count: {}", entries.len());

                                let items: Vec<Item> = entries
                                    .into_iter()
                                    .filter_map(|v| {
                                        match serde_wasm_bindgen::from_value::<Item>(v.clone()) {
                                            Ok(item) => {
                                                debug_log!(
                                                    "✅ Loaded: {} (pos: {})",
                                                    item.title,
                                                    item.position
                                                );
                                                Some(item)
                                            }
                                            Err(e) => {
                                                debug_log!("❌ Failed to deserialize: {:?}", e);
                                                debug_log!("Failed value:");
                                                debug_log!("{:?}", v);
                                                None
                                            }
                                        }
                                    })
                                    .collect();

                                debug_log!("📊 Total items successfully loaded: {}", items.len());

                                let _ = resp_tx.unbounded_send(items);
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::SavePendingMutations(mutations) => {
                        debug_log!(
                            "💾 Saving {} pending mutations to IndexedDB",
                            mutations.len()
                        );
                        let _ = db
                            .transaction(&["pending_mutations"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&mutations).unwrap();
                                tx.object_store("pending_mutations")?
                                    .put_kv(&JsValue::from_str("pending"), &js_val)
                                    .await?;
                                debug_log!("✅ Pending mutations saved");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadPendingMutations(resp_tx) => {
                        let _ = db
                            .transaction(&["pending_mutations"])
                            .run(|tx| async move {
                                debug_log!("📖 Loading pending mutations from IndexedDB...");

                                let result = tx
                                    .object_store("pending_mutations")?
                                    .get(&JsValue::from_str("pending"))
                                    .await;

                                let mutations = match result {
                                    Ok(Some(js_val)) => {
                                        // Try loading as unified Mutation first
                                        match serde_wasm_bindgen::from_value::<Vec<Mutation>>(
                                            js_val.clone(),
                                        ) {
                                            Ok(m) => {
                                                debug_log!(
                                                    "📦 Loaded {} pending mutations (unified format)",
                                                    m.len()
                                                );
                                                m
                                            }
                                            Err(_) => {
                                                // Try legacy ItemMutation format for migration
                                                debug_log!("🔄 Attempting to load legacy mutation format...");
                                                match serde_wasm_bindgen::from_value::<Vec<ItemMutation>>(
                                                    js_val,
                                                ) {
                                                    Ok(legacy_mutations) => {
                                                        debug_log!(
                                                            "📦 Loaded {} pending mutations (legacy format), converting...",
                                                            legacy_mutations.len()
                                                        );
                                                        // Convert to unified format
                                                        legacy_mutations.into_iter().map(|m| {
                                                            match m {
                                                                ItemMutation::Add(item) => Mutation::ItemAdd(item),
                                                                ItemMutation::UpdateTitle { id, title, .. } => {
                                                                    Mutation::ItemUpdateTitle { id, title }
                                                                }
                                                                ItemMutation::SetComplete { id, completed, .. } => {
                                                                    Mutation::ItemSetComplete { id, completed }
                                                                }
                                                                ItemMutation::UpdatePosition { id, position, .. } => {
                                                                    Mutation::ItemUpdatePosition { id, position }
                                                                }
                                                                ItemMutation::Delete(id) => Mutation::ItemDelete(id),
                                                            }
                                                        }).collect()
                                                    }
                                                    Err(e) => {
                                                        debug_log!("❌ Failed to deserialize pending mutations: {:?}", e);
                                                        Vec::new()
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        debug_log!("ℹ️  No pending mutations found");
                                        Vec::new()
                                    }
                                    Err(e) => {
                                        debug_log!("❌ Error loading pending mutations: {:?}", e);
                                        Vec::new()
                                    }
                                };

                                let _ = resp_tx.unbounded_send(mutations);
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::ClearPendingMutations => {
                        debug_log!("🗑️  Clearing pending mutations from IndexedDB");
                        let _ = db
                            .transaction(&["pending_mutations"])
                            .rw()
                            .run(|tx| async move {
                                tx.object_store("pending_mutations")?
                                    .delete(&JsValue::from_str("pending"))
                                    .await?;
                                debug_log!("✅ Pending mutations cleared");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::SaveLists(lists) => {
                        debug_log!("💾 Saving {} lists to IndexedDB", lists.len());
                        let _ = db
                            .transaction(&["lists"])
                            .rw()
                            .run(|tx| async move {
                                // Clear existing lists
                                tx.object_store("lists")?.clear().await?;

                                // Add all lists
                                for list in lists {
                                    let js_val = serde_wasm_bindgen::to_value(&list).unwrap();
                                    tx.object_store("lists")?.add(&js_val).await?;
                                }
                                debug_log!("✅ Lists saved to IndexedDB");
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadLists(resp_tx) => {
                        debug_log!("🔍 LoadLists request received");
                        match db
                            .transaction(&["lists"])
                            .run(|tx| async move {
                                debug_log!("📖 Loading lists from IndexedDB...");

                                let entries = tx
                                    .object_store("lists")?
                                    .get_all(None)
                                    .await
                                    .unwrap_or_default();

                                debug_log!("📦 Raw list entries count: {}", entries.len());

                                let lists: Vec<List> = entries
                                    .into_iter()
                                    .filter_map(|v| {
                                        match serde_wasm_bindgen::from_value::<List>(v.clone()) {
                                            Ok(list) => {
                                                debug_log!(
                                                    "✅ Loaded list: {} (pos: {})",
                                                    list.name,
                                                    list.position
                                                );
                                                Some(list)
                                            }
                                            Err(e) => {
                                                debug_log!(
                                                    "❌ Failed to deserialize list: {:?}",
                                                    e
                                                );
                                                None
                                            }
                                        }
                                    })
                                    .collect();

                                debug_log!("📊 Total lists successfully loaded: {}", lists.len());
                                Ok::<Vec<List>, DbError<()>>(lists)
                            })
                            .await
                        {
                            Ok(lists) => {
                                debug_log!("✅ Sending {} lists to callback", lists.len());
                                let _ = resp_tx.unbounded_send(lists);
                            }
                            Err(e) => {
                                debug_log!("❌ ERROR loading lists from IndexedDB: {:?}", e);
                                // Send empty list so callback still fires
                                let _ = resp_tx.unbounded_send(Vec::new());
                            }
                        }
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
}
