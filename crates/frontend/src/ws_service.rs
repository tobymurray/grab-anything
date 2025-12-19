use crate::app_config::FrontendConfig;
use futures::{FutureExt, SinkExt, StreamExt, channel::mpsc, select};
use gloo_net::websocket::{Message, futures::WebSocket};
use leptos::{logging::debug_log, prelude::*};
use serde::{Deserialize, Serialize};
use shared::{ItemMutation, Mutation};

/// Mutation with metadata for sending over WebSocket
#[derive(Debug, Clone)]
pub struct MutationWithMetadata {
    pub mutation: Mutation,
    pub timestamp: i64,
    pub device_id: String,
    pub sequence_number: i64,
}

/// WebSocket message types (must match backend)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WsMessage {
    /// Legacy ItemMutation (for backward compatibility)
    Mutation {
        mutation: ItemMutation,
    },
    /// Unified mutation with metadata
    UnifiedMutation {
        mutation: Mutation,
        timestamp: i64,
        device_id: String,
        sequence_number: i64,
    },
    Sync {
        timestamp: i64,
    },
    Ping,
    Pong,
}

/// WebSocket service for real-time synchronization
#[derive(Clone, Copy)]
pub struct WebSocketService {
    connected: RwSignal<bool>,
    sender: StoredValue<mpsc::UnboundedSender<MutationWithMetadata>>,
}

impl WebSocketService {
    /// Create a new WebSocket service
    /// on_mutation: callback for when a mutation is received from the server
    /// on_unified_mutation: callback for when a unified mutation is received from the server
    pub fn new(
        on_mutation: impl Fn(ItemMutation) + 'static + Clone,
        on_unified_mutation: impl Fn(Mutation) + 'static + Clone,
    ) -> Self {
        let connected = RwSignal::new(false);
        let (tx, rx) = mpsc::unbounded::<MutationWithMetadata>();
        let sender = StoredValue::new(tx);

        let service = Self { connected, sender };

        // Start connection in background
        service.connect(on_mutation, on_unified_mutation, rx);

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
        on_unified_mutation: impl Fn(Mutation) + 'static + Clone,
        mutation_rx: mpsc::UnboundedReceiver<MutationWithMetadata>,
    ) {
        let connected = self.connected;
        let sender = self.sender;

        leptos::task::spawn_local(async move {
            let mut rx = mutation_rx;

            loop {
                debug_log!("🔌 Attempting WebSocket connection...");

                match Self::connect_impl(
                    connected,
                    on_mutation.clone(),
                    on_unified_mutation.clone(),
                    &mut rx,
                    sender,
                )
                .await
                {
                    Ok(_) => {
                        debug_log!("✅ WebSocket session completed");
                    }
                    Err(e) => {
                        debug_log!("❌ WebSocket error: {}", e);
                        connected.set(false);
                    }
                }

                // Reconnect after 2 seconds
                debug_log!("🔄 Reconnecting in 2 seconds...");
                gloo_timers::future::TimeoutFuture::new(2000).await;
            }
        });
    }

    async fn connect_impl(
        connected: RwSignal<bool>,
        on_mutation: impl Fn(ItemMutation) + 'static,
        on_unified_mutation: impl Fn(Mutation) + 'static,
        mutation_rx: &mut mpsc::UnboundedReceiver<MutationWithMetadata>,
        _sender: StoredValue<mpsc::UnboundedSender<MutationWithMetadata>>,
    ) -> Result<(), String> {
        // Get WebSocket URL from configuration
        let config = FrontendConfig::get();
        let ws_url = config.ws_endpoint();

        debug_log!("📡 Connecting to WebSocket: {}", ws_url);

        let ws = WebSocket::open(&ws_url).map_err(|e| {
            let error_msg = format!(
                "❌ WEBSOCKET CONNECTION FAILED!\n\
                 URL: {}\n\
                 Error: {:?}\n\
                 \n\
                 Possible causes:\n\
                 1. Backend is not running\n\
                 2. Backend is running on a different port\n\
                 3. CORS is blocking the connection\n\
                 4. WebSocket endpoint not configured\n\
                 \n\
                 Check your configuration:\n\
                 - Frontend expects: {}\n\
                 - Make sure backend is running and accessible",
                ws_url, e, ws_url
            );
            web_sys::console::error_1(&error_msg.clone().into());
            error_msg
        })?;

        let (mut write, mut read) = ws.split();

        debug_log!("✅ WebSocket connected to: {}", ws_url);
        connected.set(true);

        loop {
            select! {
                // Handle incoming messages from server
                msg = read.next().fuse() => {
                    match msg {
                        Some(Ok(Message::Text(text))) => {
                            debug_log!("📥 WS received: {}", text);
                            if let Ok(ws_msg) = serde_json::from_str::<WsMessage>(&text) {
                                match ws_msg {
                                    WsMessage::UnifiedMutation { mutation, .. } => {
                                        debug_log!(
                                            "📥 Applying unified mutation from WebSocket: {:?}",
                                            mutation.mutation_type()
                                        );
                                        on_unified_mutation(mutation);
                                    }
                                    WsMessage::Mutation { mutation } => {
                                        debug_log!(
                                            "📥 Applying legacy mutation from WebSocket: {:?}", mutation
                                        );
                                        on_mutation(mutation);
                                    }
                                    WsMessage::Pong => {
                                        debug_log!("💓 Pong received");
                                    }
                                    _ => {
                                        debug_log!("📥 Other message: {:?}", ws_msg);
                                    }
                                }
                            } else {
                                debug_log!("⚠️ Failed to parse message: {}", text);
                            }
                        }
                        Some(Err(e)) => {
                            debug_log!("❌ WebSocket read error: {:?}", e);
                            break;
                        }
                        None => {
                            debug_log!("🔌 WebSocket stream ended");
                            break;
                        }
                        _ => {}
                    }
                }
                // Send outgoing mutations to server
                mutation_with_metadata = mutation_rx.next().fuse() => {
                    if let Some(MutationWithMetadata {
                        mutation,
                        timestamp,
                        device_id,
                        sequence_number,
                    }) = mutation_with_metadata
                    {
                        debug_log!(
                            "📤 Got unified mutation from channel: {} (seq: {})",
                            mutation.mutation_type(),
                            sequence_number
                        );
                        let msg = WsMessage::UnifiedMutation {
                            mutation,
                            timestamp,
                            device_id,
                            sequence_number,
                        };
                        match serde_json::to_string(&msg) {
                            Ok(json) => {
                                debug_log!("📤 Serialized to JSON: {}", json);
                                debug_log!("📤 About to send...");
                                match write.send(Message::Text(json)).await {
                                    Ok(_) => {
                                        debug_log!("✅ Unified mutation sent successfully via WebSocket!");
                                    }
                                    Err(e) => {
                                        debug_log!("❌ WebSocket send error: {:?}", e);
                                        break;
                                    }
                                }
                            }
                            Err(e) => {
                                debug_log!("❌ JSON serialization error: {:?}", e);
                            }
                        }
                    } else {
                        debug_log!("⚠️ Mutation channel returned None");
                    }
                }
                complete => {
                    debug_log!("⚠️ Both streams completed");
                    break;
                }
            }
        }

        connected.set(false);
        Err("WebSocket connection closed".to_string())
    }

    /// Send a unified mutation to the server with metadata
    pub fn send_mutation(
        &self,
        mutation: Mutation,
        timestamp: i64,
        device_id: String,
        sequence_number: i64,
    ) {
        self.sender.with_value(|tx| {
            let _ = tx.unbounded_send(MutationWithMetadata {
                mutation,
                timestamp,
                device_id,
                sequence_number,
            });
        });
    }
}
