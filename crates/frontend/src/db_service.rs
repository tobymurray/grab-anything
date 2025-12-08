use futures::{SinkExt, StreamExt, channel::mpsc};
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
            console::log_1(&"Opening IndexedDB...".into());

            let factory = Factory::<()>::get().unwrap();
            let db: Database<()> = factory
                .open("database", 1, |evt| async move {
                    let db = evt.database();
                    db.build_object_store("store").key_path("id").create()?;
                    Ok::<(), DbError<()>>(())
                })
                .await
                .unwrap();

            console::log_1(&"DB opened".into());

            while let Some(req) = rx.next().await {
                match req {
                    DbRequest::Add(item) => {
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).unwrap();
                                tx.object_store("store")?.add(&js_val).await?;
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Update(item) => {
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(|tx| async move {
                                let js_val = serde_wasm_bindgen::to_value(&item).unwrap();
                                tx.object_store("store")?.put(&js_val).await?;
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::Delete(id) => {
                        let _ = db
                            .transaction(&["store"])
                            .rw()
                            .run(move |tx| async move {
                                tx.object_store("store")?
                                    .delete(&JsValue::from_str(&id.to_string()))
                                    .await?;
                                Ok::<(), DbError<()>>(())
                            })
                            .await;
                    }
                    DbRequest::LoadAll(resp_tx) => {
                        let _ = db
                            .transaction(&["store"])
                            .run(|tx| async move {
                                console::log_1(&"Loading all items...".into());

                                let entries = tx
                                    .object_store("store")?
                                    .get_all(None)
                                    .await
                                    .unwrap_or_default();

                                console::log_1(
                                    &format!("Raw entries count: {}", entries.len()).into(),
                                );

                                let items: Vec<Item> = entries
                                    .into_iter()
                                    .filter_map(|v| {
                                        match serde_wasm_bindgen::from_value::<Item>(v.clone()) {
                                            Ok(item) => {
                                                console::log_1(
                                                    &format!("Loaded item: {:?}", item).into(),
                                                );
                                                Some(item)
                                            }
                                            Err(e) => {
                                                console::log_1(
                                                    &format!("Failed to deserialize: {:?}", e)
                                                        .into(),
                                                );
                                                console::log_1(&v);
                                                None
                                            }
                                        }
                                    })
                                    .collect();

                                console::log_1(
                                    &format!("Total items loaded: {}", items.len()).into(),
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
        let mut tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.send(DbRequest::Add(item)).await;
        });
    }

    pub fn update(&self, item: Item) {
        let mut tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.send(DbRequest::Update(item)).await;
        });
    }

    pub fn delete(&self, id: Uuid) {
        let mut tx = self.sender.clone();
        spawn_local(async move {
            let _ = tx.send(DbRequest::Delete(id)).await;
        });
    }

    pub fn load_all(&self, callback: impl FnOnce(Vec<Item>) + 'static) {
        let mut tx = self.sender.clone();
        spawn_local(async move {
            let (resp_tx, mut resp_rx) = mpsc::unbounded();
            let _ = tx.send(DbRequest::LoadAll(resp_tx)).await;
            if let Some(items) = resp_rx.next().await {
                callback(items);
            }
        });
    }
}
