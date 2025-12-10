use futures::{StreamExt, SinkExt, channel::mpsc, select, FutureExt};
use gloo_net::websocket::{Message, futures::WebSocket};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use shared::ItemMutation;

/// WebSocket message types (must match backend)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WsMessage {
    Mutation { mutation: ItemMutation },
    Sync { timestamp: i64 },
    Ping,
    Pong,
}

/// WebSocket service for real-time synchronization
#[derive(Clone, Copy)]
pub struct WebSocketService {
    connected: RwSignal<bool>,
    sender: StoredValue<mpsc::UnboundedSender<ItemMutation>>,
}

impl WebSocketService {
    pub fn new(on_mutation: impl Fn(ItemMutation) + 'static + Clone) -> Self {
        let connected = RwSignal::new(false);
        let (tx, rx) = mpsc::unbounded::<ItemMutation>();
        let sender = StoredValue::new(tx);

        let service = Self { connected, sender };

        // Start connection in background
        service.connect(on_mutation, rx);

        service
    }

    /// Check if WebSocket is connected
    pub fn is_connected(&self) -> bool {
        self.connected.get_untracked()
    }

    /// Connect to WebSocket server
    fn connect(
        &self,
        on_mutation: impl Fn(ItemMutation) + 'static + Clone,
        mutation_rx: mpsc::UnboundedReceiver<ItemMutation>,
    ) {
        let connected = self.connected;
        let sender = self.sender;

        leptos::task::spawn_local(async move {
            let mut rx = mutation_rx;

            loop {
                web_sys::console::log_1(&"🔌 Attempting WebSocket connection...".into());

                match Self::connect_impl(connected, on_mutation.clone(), &mut rx, sender).await {
                    Ok(_) => {
                        web_sys::console::log_1(&"✅ WebSocket session completed".into());
                    }
                    Err(e) => {
                        web_sys::console::log_1(&format!("❌ WebSocket error: {}", e).into());
                        connected.set(false);
                    }
                }

                // Reconnect after 2 seconds
                web_sys::console::log_1(&"🔄 Reconnecting in 2 seconds...".into());
                gloo_timers::future::TimeoutFuture::new(2000).await;
            }
        });
    }

    async fn connect_impl(
        connected: RwSignal<bool>,
        on_mutation: impl Fn(ItemMutation) + 'static,
        mutation_rx: &mut mpsc::UnboundedReceiver<ItemMutation>,
        sender: StoredValue<mpsc::UnboundedSender<ItemMutation>>,
    ) -> Result<(), String> {
        // Determine WebSocket URL based on current location
        let ws_url = Self::get_ws_url();
        web_sys::console::log_1(&format!("📡 Opening WebSocket: {}", ws_url).into());

        let ws =
            WebSocket::open(&ws_url).map_err(|e| format!("Failed to open WebSocket: {:?}", e))?;
        let (mut write, mut read) = ws.split();

        web_sys::console::log_1(&"✅ WebSocket connection established!".into());
        connected.set(true);

        loop {
            select! {
                // Handle incoming messages from server
                msg = read.next().fuse() => {
                    match msg {
                        Some(Ok(Message::Text(text))) => {
                            web_sys::console::log_1(&format!("📥 WS received: {}", text).into());
                            if let Ok(ws_msg) = serde_json::from_str::<WsMessage>(&text) {
                                match ws_msg {
                                    WsMessage::Mutation { mutation } => {
                                        web_sys::console::log_1(
                                            &format!("📥 Applying mutation from WebSocket: {:?}", mutation).into(),
                                        );
                                        on_mutation(mutation);
                                    }
                                    WsMessage::Pong => {
                                        web_sys::console::log_1(&"💓 Pong received".into());
                                    }
                                    _ => {
                                        web_sys::console::log_1(&format!("📥 Other message: {:?}", ws_msg).into());
                                    }
                                }
                            } else {
                                web_sys::console::log_1(&format!("⚠️ Failed to parse message: {}", text).into());
                            }
                        }
                        Some(Err(e)) => {
                            web_sys::console::log_1(&format!("❌ WebSocket read error: {:?}", e).into());
                            break;
                        }
                        None => {
                            web_sys::console::log_1(&"🔌 WebSocket stream ended".into());
                            break;
                        }
                        _ => {}
                    }
                }
                // Send outgoing mutations to server
                mutation = mutation_rx.next().fuse() => {
                    if let Some(mutation) = mutation {
                        web_sys::console::log_1(&format!("📤 Got mutation from channel: {:?}", mutation).into());
                        let msg = WsMessage::Mutation { mutation };
                        match serde_json::to_string(&msg) {
                            Ok(json) => {
                                web_sys::console::log_1(&format!("📤 Serialized to JSON: {}", json).into());
                                web_sys::console::log_1(&"📤 About to send...".into());
                                match write.send(Message::Text(json)).await {
                                    Ok(_) => {
                                        web_sys::console::log_1(&"✅ Mutation sent successfully via WebSocket!".into());
                                    }
                                    Err(e) => {
                                        web_sys::console::log_1(&format!("❌ WebSocket send error: {:?}", e).into());
                                        break;
                                    }
                                }
                            }
                            Err(e) => {
                                web_sys::console::log_1(&format!("❌ JSON serialization error: {:?}", e).into());
                            }
                        }
                    } else {
                        web_sys::console::log_1(&"⚠️ Mutation channel returned None".into());
                    }
                }
                complete => {
                    web_sys::console::log_1(&"⚠️ Both streams completed".into());
                    break;
                }
            }
        }

        connected.set(false);
        Err("WebSocket connection closed".to_string())
    }

    /// Get WebSocket URL based on current location
    fn get_ws_url() -> String {
        // In development, always use port 3000 (backend port)
        // In production, use the current host
        if let Some(window) = web_sys::window() {
            if let Some(location) = window.location().host().ok() {
                // Check if we're in development (served by Trunk on 8080)
                if location.contains("localhost:8080") || location.contains("127.0.0.1:8080") {
                    return "ws://localhost:3000/api/ws".to_string();
                }

                let protocol = if window.location().protocol().ok() == Some("https:".to_string()) {
                    "wss:"
                } else {
                    "ws:"
                };
                return format!("{}//{}/api/ws", protocol, location);
            }
        }
        // Fallback for development
        "ws://localhost:3000/api/ws".to_string()
    }

    /// Send a mutation to the server
    pub fn send_mutation(&self, mutation: ItemMutation) {
        self.sender.with_value(|tx| {
            let _ = tx.unbounded_send(mutation);
        });
    }
}
