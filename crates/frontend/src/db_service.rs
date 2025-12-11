use futures::{StreamExt, channel::mpsc};
use indexed_db::{Database, Error as DbError, Factory};
use leptos::{logging::debug_log, task::spawn_local};
use serde_wasm_bindgen;
use shared::Item;
use uuid::Uuid;
use web_sys::wasm_bindgen::JsValue;

/// Requests for the DB task
#[derive(Clone)]
pub enum DbRequest {
    Add(Item),
    Update(Item),
    Delete(Uuid),
    LoadAll(mpsc::UnboundedSender<Vec<Item>>),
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

            // Bump version to 3 to ensure schema is fresh with position field
            let db: Database<()> = factory
                .open("database", 3, |evt| async move {
                    debug_log!(
                        "🔨 Database upgrade triggered (old version: {})",
                        evt.old_version()
                    );
                    let db = evt.database();

                    // Delete old store if it exists
                    if evt.old_version() > 0 {
                        debug_log!("🗑️  Deleting old object store");
                        if db.object_store_names().iter().any(|name| name == "store") {
                            let _ = db.delete_object_store("store");
                            debug_log!("✅ Old store deleted");
                        }
                    }

                    // Create new store
                    debug_log!("✨ Creating new object store with 'id' key path");
                    db.build_object_store("store").key_path("id").create()?;
                    debug_log!("✅ New store created");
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
}
