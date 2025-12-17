use crate::app_config::FrontendConfig;
use futures::{StreamExt, channel::mpsc};
use leptos::task::spawn_local;
use leptos::{logging::debug_log, prelude::*};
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
    list_id: Uuid,
    title: String,
    completed: bool,
    position: f64,
    updated_at: i64,
}

impl From<DbItem> for Item {
    fn from(item: DbItem) -> Self {
        Item {
            id: item.id,
            list_id: item.list_id,
            title: item.title,
            completed: item.completed,
            position: item.position,
            updated_at: item.updated_at,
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
    /// Tracks the last successful sync with server to enable incremental sync
    /// (only fetch mutations since this timestamp). Updated via RwSignal methods.
    #[allow(dead_code)] // False positive: accessed via get_untracked() and set()
    last_sync_timestamp: RwSignal<Option<i64>>,
}

impl SyncService {
    pub fn new() -> Self {
        let (tx, mut rx) = mpsc::unbounded::<(SyncRequest, mpsc::UnboundedSender<SyncResponse>)>();
        let sender = StoredValue::new(tx);
        let last_sync_timestamp = RwSignal::new(None);

        spawn_local({
            async move {
                while let Some((req, resp_tx)) = rx.next().await {
                    match req {
                        SyncRequest::GetAll => {
                            debug_log!("Fetching all items from server...");

                            match fetch_all_items().await {
                                Ok(items) => {
                                    debug_log!(
                                        "Successfully received {} items from server",
                                        items.len()
                                    );
                                    // Update last_sync_timestamp to now so subsequent syncs
                                    // only fetch new mutations
                                    let now = shared::current_timestamp_ms();
                                    last_sync_timestamp.set(Some(now));
                                    debug_log!("Updated last_sync_timestamp to {}", now);

                                    let _ = resp_tx.unbounded_send(SyncResponse::AllItems(items));
                                }
                                Err(e) => {
                                    debug_log!("ERROR fetching items from server: {}", e);
                                }
                            }
                        }
                        SyncRequest::Sync(mutations) => {
                            debug_log!("Syncing {} mutations to server...", mutations.len());

                            let last_sync = last_sync_timestamp.get_untracked();

                            match sync_mutations(mutations, last_sync).await {
                                Ok((server_mutations, new_timestamp)) => {
                                    debug_log!(
                                        "Received {} mutations from server",
                                        server_mutations.len()
                                    );
                                    last_sync_timestamp.set(Some(new_timestamp));
                                    let _ = resp_tx
                                        .unbounded_send(SyncResponse::Mutations(server_mutations));
                                }
                                Err(e) => {
                                    debug_log!("Sync failed: {}", e);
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
        debug_log!("❌ HTTP {} error: {}", status, body);
        return Err(format!("HTTP error: {} - {}", status, body));
    }

    let sync_response: SyncResponsePayload = response
        .json()
        .await
        .map_err(|e| format!("JSON parse error: {:?}", e))?;

    Ok((sync_response.mutations, sync_response.timestamp))
}
