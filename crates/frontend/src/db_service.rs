use futures::{StreamExt, channel::mpsc};
use indexed_db::{Database, Error as DbError, Factory};
use leptos::task::spawn_local;
use serde_wasm_bindgen;
use shared::Item;
use uuid::Uuid;
use web_sys::{console, wasm_bindgen::JsValue};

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
            console::log_1(&"🔧 Opening IndexedDB...".into());

            let factory = Factory::<()>::get().unwrap();

            // Bump version to 3 to ensure schema is fresh with position field
            let db: Database<()> = factory
                .open("database", 3, |evt| async move {
                    console::log_1(
                        &format!(
                            "🔨 Database upgrade triggered (old version: {})",
                            evt.old_version()
                        )
                        .into(),
                    );
                    let db = evt.database();

                    // Delete old store if it exists
                    if evt.old_version() > 0 {
                        console::log_1(&"🗑️  Deleting old object store".into());
                        if db.object_store_names().iter().any(|name| name == "store") {
                            let _ = db.delete_object_store("store");
                            console::log_1(&"✅ Old store deleted".into());
                        }
                    }

                    // Create new store
                    console::log_1(&"✨ Creating new object store with 'id' key path".into());
                    db.build_object_store("store").key_path("id").create()?;
                    console::log_1(&"✅ New store created".into());
                    Ok::<(), DbError<()>>(())
                })
                .await
                .unwrap();

            console::log_1(&"✅ DB opened successfully".into());

            while let Some(req) = rx.next().await {
                match req {
                    DbRequest::Add(item) => {
                        console::log_1(
                            &format!("💾 Adding item: {:?} ({})", item.id, item.title).into(),
                        );
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).unwrap();
                                console::log_1(&"📝 Serialized item for storage".into());
                                tx.object_store("store")?.add(&js_val).await?;
                                console::log_1(&"✅ Item added to IndexedDB".into());
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Update(item) => {
                        console::log_1(
                            &format!("📝 Updating item: {:?} ({})", item.id, item.title).into(),
                        );
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).unwrap();
                                tx.object_store("store")?.put(&js_val).await?;
                                console::log_1(&"✅ Item updated in IndexedDB".into());
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Delete(id) => {
                        console::log_1(&format!("🗑️  Deleting item: {:?}", id).into());
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(move |tx| async move {
                                tx.object_store("store")?
                                    .delete(&JsValue::from_str(&id.to_string()))
                                    .await?;
                                console::log_1(&"✅ Item deleted from IndexedDB".into());
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadAll(resp_tx) => {
                        let _ = db
                            .transaction(&["store"])
                            .run(|tx| async move {
                                console::log_1(&"📖 Loading all items from IndexedDB...".into());

                                let entries = tx
                                    .object_store("store")?
                                    .get_all(None)
                                    .await
                                    .unwrap_or_default();

                                console::log_1(
                                    &format!("📦 Raw entries count: {}", entries.len()).into(),
                                );

                                let items: Vec<Item> = entries
                                    .into_iter()
                                    .filter_map(|v| {
                                        match serde_wasm_bindgen::from_value::<Item>(v.clone()) {
                                            Ok(item) => {
                                                console::log_1(
                                                    &format!(
                                                        "✅ Loaded: {} (pos: {})",
                                                        item.title, item.position
                                                    )
                                                    .into(),
                                                );
                                                Some(item)
                                            }
                                            Err(e) => {
                                                console::log_1(
                                                    &format!("❌ Failed to deserialize: {:?}", e)
                                                        .into(),
                                                );
                                                console::log_1(&"Failed value:".into());
                                                console::log_1(&v);
                                                None
                                            }
                                        }
                                    })
                                    .collect();

                                console::log_1(
                                    &format!("📊 Total items successfully loaded: {}", items.len())
                                        .into(),
                                );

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
