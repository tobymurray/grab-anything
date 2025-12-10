use crate::app_config::FrontendConfig;
use futures::{StreamExt, channel::mpsc};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::{Deserialize, Serialize};
use shared::{Item, ItemMutation};
use uuid::Uuid;
use web_sys::console;

#[derive(Debug, Serialize)]
struct SyncRequestPayload {
    mutations: Vec<ItemMutation>,
    last_sync_timestamp: Option<i64>,
    device_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SyncResponsePayload {
    mutations: Vec<ItemMutation>,
    timestamp: i64,
}

#[derive(Debug, Deserialize)]
struct DbItem {
    id: Uuid,
    title: String,
    completed: bool,
    position: f64,
}

impl From<DbItem> for Item {
    fn from(item: DbItem) -> Self {
        Item {
            id: item.id,
            title: item.title,
            completed: item.completed,
            position: item.position,
        }
    }
}

pub enum SyncRequest {
    Sync(Vec<ItemMutation>),
    GetAll,
}

pub enum SyncResponse {
    Mutations(Vec<ItemMutation>),
    AllItems(Vec<Item>),
}

#[derive(Clone, Copy)]
pub struct SyncService {
    sender: StoredValue<mpsc::UnboundedSender<(SyncRequest, mpsc::UnboundedSender<SyncResponse>)>>,
    last_sync_timestamp: RwSignal<Option<i64>>,
}

impl SyncService {
    pub fn new() -> Self {
        let (tx, mut rx) = mpsc::unbounded::<(SyncRequest, mpsc::UnboundedSender<SyncResponse>)>();
        let sender = StoredValue::new(tx);
        let last_sync_timestamp = RwSignal::new(None);

        spawn_local({
            let last_sync_timestamp = last_sync_timestamp;
            async move {
                while let Some((req, resp_tx)) = rx.next().await {
                    match req {
                        SyncRequest::GetAll => {
                            console::log_1(&"Fetching all items from server...".into());

                            match fetch_all_items().await {
                                Ok(items) => {
                                    console::log_1(
                                        &format!(
                                            "Successfully received {} items from server",
                                            items.len()
                                        )
                                        .into(),
                                    );
                                    let _ = resp_tx.unbounded_send(SyncResponse::AllItems(items));
                                }
                                Err(e) => {
                                    console::log_1(
                                        &format!("ERROR fetching items from server: {}", e).into(),
                                    );
                                }
                            }
                        }
                        SyncRequest::Sync(mutations) => {
                            console::log_1(
                                &format!("Syncing {} mutations to server...", mutations.len())
                                    .into(),
                            );

                            let last_sync = last_sync_timestamp.get_untracked();

                            match sync_mutations(mutations, last_sync).await {
                                Ok((server_mutations, new_timestamp)) => {
                                    console::log_1(
                                        &format!(
                                            "Received {} mutations from server",
                                            server_mutations.len()
                                        )
                                        .into(),
                                    );
                                    last_sync_timestamp.set(Some(new_timestamp));
                                    let _ = resp_tx
                                        .unbounded_send(SyncResponse::Mutations(server_mutations));
                                }
                                Err(e) => {
                                    console::log_1(&format!("Sync failed: {}", e).into());
                                }
                            }
                        }
                    }
                }
            }
        });

        Self {
            sender,
            last_sync_timestamp,
        }
    }

    pub fn fetch_all(&self, callback: impl FnOnce(Vec<Item>) + 'static) {
        self.sender.with_value(|tx| {
            let tx = tx.clone();
            spawn_local(async move {
                let (resp_tx, mut resp_rx) = mpsc::unbounded();
                let _ = tx.unbounded_send((SyncRequest::GetAll, resp_tx));

                if let Some(SyncResponse::AllItems(items)) = resp_rx.next().await {
                    callback(items);
                }
            });
        });
    }

    pub fn sync(
        &self,
        mutations: Vec<ItemMutation>,
        callback: impl FnOnce(Vec<ItemMutation>) + 'static,
    ) {
        self.sender.with_value(|tx| {
            let tx = tx.clone();
            spawn_local(async move {
                let (resp_tx, mut resp_rx) = mpsc::unbounded();
                let _ = tx.unbounded_send((SyncRequest::Sync(mutations), resp_tx));

                if let Some(SyncResponse::Mutations(mutations)) = resp_rx.next().await {
                    callback(mutations);
                }
            });
        });
    }
}

async fn fetch_all_items() -> Result<Vec<Item>, String> {
    let config = FrontendConfig::get();
    let url = config.api_endpoint("items");

    let response = gloo_net::http::Request::get(&url)
        .send()
        .await
        .map_err(|e| {
            let error = format!(
                "❌ Failed to fetch items from {}\nError: {:?}\n\
                Make sure the backend is running at: {}",
                url, e, config.api_url
            );
            console::error_1(&error.clone().into());
            error
        })?;

    if !response.ok() {
        let error = format!("HTTP error {}: {}", response.status(), url);
        console::error_1(&error.clone().into());
        return Err(error);
    }

    let db_items: Vec<DbItem> = response
        .json()
        .await
        .map_err(|e| format!("JSON parse error: {:?}", e))?;

    Ok(db_items.into_iter().map(Item::from).collect())
}

async fn sync_mutations(
    mutations: Vec<ItemMutation>,
    last_sync_timestamp: Option<i64>,
) -> Result<(Vec<ItemMutation>, i64), String> {
    let config = FrontendConfig::get();
    let url = config.api_endpoint("sync");

    let request = SyncRequestPayload {
        mutations,
        last_sync_timestamp,
        device_id: None, // TODO: Generate and store device ID
    };

    let response = gloo_net::http::Request::post(&url)
        .json(&request)
        .map_err(|e| format!("JSON serialize error: {:?}", e))?
        .send()
        .await
        .map_err(|e| {
            let error = format!(
                "❌ Failed to sync with {}\nError: {:?}\n\
                Make sure the backend is running at: {}",
                url, e, config.api_url
            );
            console::error_1(&error.clone().into());
            error
        })?;

    if !response.ok() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        console::log_1(&format!("❌ HTTP {} error: {}", status, body).into());
        return Err(format!("HTTP error: {} - {}", status, body));
    }

    let sync_response: SyncResponsePayload = response
        .json()
        .await
        .map_err(|e| format!("JSON parse error: {:?}", e))?;

    Ok((sync_response.mutations, sync_response.timestamp))
}
