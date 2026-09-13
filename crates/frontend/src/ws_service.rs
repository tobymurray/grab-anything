use crate::app_config::FrontendConfig;
use crate::log_debug;
use futures::{FutureExt, SinkExt, StreamExt, channel::mpsc, select};
use gloo_net::websocket::{Message, futures::WebSocket};
use leptos::prelude::*;
use shared::{Mutation, WsMessage};
use uuid::Uuid;

/// Mutation with metadata for sending over WebSocket
#[derive(Debug, Clone)]
pub struct MutationWithMetadata {
    pub mutation: Mutation,
    pub timestamp: i64,
    pub device_id: String,
    pub sequence_number: i64,
}

/// WebSocket service for real-time synchronization
#[derive(Clone, Copy)]
pub struct WebSocketService {
    connected: RwSignal<bool>,
    /// True after the server sends AuthAck with at least one subscribed list.
    /// Cleared on disconnect. Useful for tests waiting on `[data-ws-state="authenticated"]`.
    authenticated: RwSignal<bool>,
    /// Lists the server acknowledged in `AuthAck` for the current connection.
    /// The server drops inbound mutations for any other list, so the store
    /// only sends over the socket for lists in this set and lets HTTP sync
    /// carry the rest. Cleared on disconnect.
    subscribed: RwSignal<Vec<Uuid>>,
    /// Cumulative count of mutations missed due to broadcast channel overflow.
    /// Incremented each time the server sends ResyncRequired. Watched by the
    /// store to trigger an HTTP sync.
    resync_trigger: RwSignal<u64>,
    sender: StoredValue<mpsc::UnboundedSender<MutationWithMetadata>>,
    /// Sending on this channel breaks the current connection so the outer
    /// reconnect loop picks up the latest token set.
    reconnect_tx: StoredValue<mpsc::UnboundedSender<()>>,
}

impl WebSocketService {
    /// Create a new WebSocket service.
    ///
    /// - `on_unified_mutation`: callback fired for each `WsMessage::UnifiedMutation` from the server.
    /// - `tokens_provider`: returns the set of capability tokens this client should
    ///   present in the `WsMessage::Auth` handshake. Called once per connection
    ///   attempt, so newly minted tokens are picked up on the next reconnect.
    pub fn new(
        on_unified_mutation: impl Fn(Mutation) + 'static + Clone,
        tokens_provider: impl Fn() -> Vec<String> + 'static + Clone,
    ) -> Self {
        let connected = RwSignal::new(false);
        let authenticated = RwSignal::new(false);
        let subscribed = RwSignal::new(Vec::new());
        let resync_trigger = RwSignal::new(0u64);
        let (tx, rx) = mpsc::unbounded::<MutationWithMetadata>();
        let sender = StoredValue::new(tx);
        let (reconnect_sender, reconnect_rx) = mpsc::unbounded::<()>();
        let reconnect_tx = StoredValue::new(reconnect_sender);

        let service = Self {
            connected,
            authenticated,
            subscribed,
            resync_trigger,
            sender,
            reconnect_tx,
        };

        // Start connection in background
        service.connect(on_unified_mutation, tokens_provider, rx, reconnect_rx);

        service
    }

    /// Drop the current WebSocket connection so it reconnects on the next
    /// outer loop iteration.  Used after a new capability token is added so
    /// the next `Auth` handshake covers it.
    pub fn request_reconnect(&self) {
        self.reconnect_tx.with_value(|tx| {
            let _ = tx.unbounded_send(());
        });
    }

    /// True if the current connection is authenticated for `list_id`, i.e. a
    /// mutation for that list sent now will be applied rather than dropped.
    pub fn is_subscribed(&self, list_id: Uuid) -> bool {
        self.connected.get_untracked() && self.subscribed.with_untracked(|s| s.contains(&list_id))
    }

    /// Reactive signal tracking connection state (true = connected)
    pub fn connected_signal(&self) -> ReadSignal<bool> {
        self.connected.read_only()
    }

    /// Reactive signal that is true once the server sends AuthAck with ≥1 subscribed list.
    /// Resets to false on every disconnect. Use `[data-ws-state="authenticated"]` in tests.
    pub fn authenticated_signal(&self) -> ReadSignal<bool> {
        self.authenticated.read_only()
    }

    /// Reactive signal that increments whenever the server reports a broadcast overflow.
    /// Watch this to trigger an HTTP resync.
    pub fn resync_signal(&self) -> ReadSignal<u64> {
        self.resync_trigger.read_only()
    }

    /// Connect to WebSocket server
    fn connect(
        &self,
        on_unified_mutation: impl Fn(Mutation) + 'static + Clone,
        tokens_provider: impl Fn() -> Vec<String> + 'static + Clone,
        mutation_rx: mpsc::UnboundedReceiver<MutationWithMetadata>,
        reconnect_rx: mpsc::UnboundedReceiver<()>,
    ) {
        let connected = self.connected;
        let authenticated = self.authenticated;
        let subscribed = self.subscribed;
        let resync_trigger = self.resync_trigger;
        let sender = self.sender;

        leptos::task::spawn_local(async move {
            let mut rx = mutation_rx;
            let mut reconnect_rx = reconnect_rx;
            let mut backoff_ms: u32 = 1_000;

            loop {
                log_debug!("🔌 Attempting WebSocket connection...");

                let succeeded = match Self::connect_impl(
                    connected,
                    authenticated,
                    subscribed,
                    resync_trigger,
                    on_unified_mutation.clone(),
                    tokens_provider.clone(),
                    &mut rx,
                    &mut reconnect_rx,
                    sender,
                )
                .await
                {
                    Ok(_) => {
                        log_debug!("✅ WebSocket session completed");
                        true
                    }
                    Err(_e) => {
                        log_debug!("❌ WebSocket error: {}", _e);
                        connected.set(false);
                        authenticated.set(false);
                        subscribed.set(Vec::new());
                        false
                    }
                };

                if succeeded {
                    // Reset backoff after a successful connection
                    backoff_ms = 1_000;
                }

                log_debug!("🔄 Reconnecting in {}ms...", backoff_ms);
                gloo_timers::future::TimeoutFuture::new(backoff_ms).await;

                if !succeeded {
                    // Double the backoff for the next failure, cap at 30s
                    backoff_ms = (backoff_ms * 2).min(30_000);
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    async fn connect_impl(
        connected: RwSignal<bool>,
        authenticated: RwSignal<bool>,
        subscribed: RwSignal<Vec<Uuid>>,
        resync_trigger: RwSignal<u64>,
        on_unified_mutation: impl Fn(Mutation) + 'static,
        tokens_provider: impl Fn() -> Vec<String> + 'static,
        mutation_rx: &mut mpsc::UnboundedReceiver<MutationWithMetadata>,
        reconnect_rx: &mut mpsc::UnboundedReceiver<()>,
        _sender: StoredValue<mpsc::UnboundedSender<MutationWithMetadata>>,
    ) -> Result<(), String> {
        // Drain any reconnect signals from before this attempt — we're about
        // to use the latest token set anyway.
        while reconnect_rx.try_recv().is_ok() {}
        // Get WebSocket URL from configuration
        let config = FrontendConfig::get();
        let ws_url = config.ws_endpoint();

        log_debug!("📡 Connecting to WebSocket: {}", ws_url);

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

        log_debug!("✅ WebSocket connected to: {}", ws_url);

        // Phase 6.3 handshake: server expects an `Auth` message within its
        // `ws_auth_timeout` window (5 s by default) and will close the
        // connection otherwise. We send it before any mutation traffic.
        let tokens = tokens_provider();
        log_debug!("🔑 Sending WS Auth with {} token(s)", tokens.len());
        let auth_msg = WsMessage::Auth { tokens };
        match serde_json::to_string(&auth_msg) {
            Ok(json) => {
                if let Err(e) = write.send(Message::Text(json)).await {
                    return Err(format!("Failed to send Auth message: {e:?}"));
                }
            }
            Err(e) => return Err(format!("Failed to serialize Auth message: {e:?}")),
        }

        connected.set(true);

        loop {
            select! {
                // Handle incoming messages from server
                msg = read.next().fuse() => {
                    match msg {
                        Some(Ok(Message::Text(text))) => {
                            log_debug!("📥 WS received: {}", text);
                            if let Ok(ws_msg) = serde_json::from_str::<WsMessage>(&text) {
                                match ws_msg {
                                    WsMessage::UnifiedMutation { mutation, .. } => {
                                        log_debug!(
                                            "📥 Applying unified mutation from WebSocket: {:?}",
                                            mutation.mutation_type()
                                        );
                                        on_unified_mutation(mutation);
                                    }
                                    WsMessage::ResyncRequired { missed } => {
                                        log_debug!(
                                            "⚠️ Server broadcast overflow: {} mutations missed — triggering resync",
                                            missed
                                        );
                                        resync_trigger.update(|n| *n = n.saturating_add(missed));
                                    }
                                    WsMessage::Pong => {
                                        log_debug!("💓 Pong received");
                                    }
                                    WsMessage::AuthAck { subscribed_lists } => {
                                        log_debug!(
                                            "🔑 WS auth acknowledged: subscribed to {} list(s)",
                                            subscribed_lists.len()
                                        );
                                        if !subscribed_lists.is_empty() {
                                            authenticated.set(true);
                                        }
                                        subscribed.set(subscribed_lists);
                                    }
                                    _ => {
                                        log_debug!("📥 Other message: {:?}", ws_msg);
                                    }
                                }
                            } else {
                                log_debug!("⚠️ Failed to parse message: {}", text);
                            }
                        }
                        Some(Err(_e)) => {
                            log_debug!("❌ WebSocket read error: {:?}", _e);
                            break;
                        }
                        None => {
                            log_debug!("🔌 WebSocket stream ended");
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
                        log_debug!(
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
                                log_debug!("📤 Serialized to JSON: {}", json);
                                log_debug!("📤 About to send...");
                                match write.send(Message::Text(json)).await {
                                    Ok(_) => {
                                        log_debug!("✅ Unified mutation sent successfully via WebSocket!");
                                    }
                                    Err(_e) => {
                                        log_debug!("❌ WebSocket send error: {:?}", _e);
                                        break;
                                    }
                                }
                            }
                            Err(_e) => {
                                log_debug!("❌ JSON serialization error: {:?}", _e);
                            }
                        }
                    } else {
                        log_debug!("⚠️ Mutation channel returned None");
                    }
                }
                // Reconnect requested (e.g. after a new capability token was
                // saved): break out so the outer loop reconnects with the
                // updated token set.
                _ = reconnect_rx.next().fuse() => {
                    log_debug!("🔄 Reconnect requested (token set changed); closing WS cleanly");
                    // Close with a normal-closure frame instead of dropping the
                    // halves: the server sees an orderly close, and WebKit does
                    // not report "the network connection was lost" on the console.
                    if let Ok(ws) = write.reunite(read) {
                        let _ = ws.close(Some(1000), Some("token set changed"));
                    }
                    connected.set(false);
                    authenticated.set(false);
                    subscribed.set(Vec::new());
                    return Ok(());
                }
                complete => {
                    log_debug!("⚠️ Both streams completed");
                    break;
                }
            }
        }

        connected.set(false);
        authenticated.set(false);
        subscribed.set(Vec::new());
        Ok(())
    }

    /// Send a unified mutation to the server with metadata
    pub fn send_mutation(&self, mutation: Mutation, timestamp: i64, device_id: String, sequence_number: i64) {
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
