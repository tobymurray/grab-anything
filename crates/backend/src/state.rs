use shared::Mutation;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::broadcast;
use tracing::warn;
use uuid::Uuid;

use crate::db::Database;

/// A mutation the database accepted, with the per-list sequence number it was assigned.
#[derive(Debug, Clone)]
pub struct AppliedMutation {
    pub list_id: Uuid,
    pub seq: i64,
    pub device_id: String,
    pub mutation: Mutation,
}

/// Shared application state
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<AppliedMutation>,
    /// Number of currently connected WebSocket clients.
    pub ws_client_count: Arc<AtomicUsize>,
    /// Total mutations broadcast since server start (monotonically increasing).
    pub mutation_count: Arc<AtomicU64>,
    /// How long the WebSocket handler waits for the initial `Auth` message before
    /// closing the connection.  Defaults to 5 s; tests use a shorter value.
    pub ws_auth_timeout: Duration,
    /// A WebSocket that sends nothing for this long, not even a reply to our pings, is closed.
    pub ws_idle_timeout: Duration,
    /// When `false`, all auth checks are bypassed (BOOTSTRAP_AUTH=off).
    pub auth_required: bool,
}

impl AppState {
    pub fn new(db: Database) -> Self {
        Self::new_with_auth_timeout(db, Duration::from_secs(5))
    }

    /// Construct with a custom auth timeout (useful for tests that need fast timeouts).
    pub fn new_with_auth_timeout(db: Database, ws_auth_timeout: Duration) -> Self {
        // Create broadcast channel for real-time mutation notifications.
        // Buffer size of 1000: large enough to absorb bursts without dropping
        // messages to lagged clients. Clients that still lag receive a
        // ResyncRequired message and recover via HTTP sync.
        let (tx, _) = broadcast::channel(1000);

        Self {
            db,
            mutation_tx: tx,
            ws_client_count: Arc::new(AtomicUsize::new(0)),
            mutation_count: Arc::new(AtomicU64::new(0)),
            ws_auth_timeout,
            ws_idle_timeout: Duration::from_secs(90),
            auth_required: true,
        }
    }

    /// Broadcast a mutation scoped to a specific list.
    ///
    /// The `list_id` is carried in the broadcast envelope so that WebSocket
    /// clients can filter to only the lists they are authorized for (6.3).
    pub fn broadcast_to_list(&self, list_id: Uuid, seq: i64, device_id: &str, mutation: Mutation) {
        let total = self.mutation_count.fetch_add(1, Ordering::Relaxed) + 1;
        let queue_depth = self.mutation_tx.len();

        if queue_depth > 500 {
            warn!(
                queue_depth,
                total_mutations = total,
                "Broadcast channel pressure: consider increasing buffer"
            );
        }

        // We don't care if there are no receivers
        let _ = self.mutation_tx.send(AppliedMutation {
            list_id,
            seq,
            device_id: device_id.to_string(),
            mutation,
        });
    }

    pub fn subscribe_mutations(&self) -> broadcast::Receiver<AppliedMutation> {
        self.mutation_tx.subscribe()
    }

    /// Increment the WebSocket client count and return the new value.
    pub fn ws_connect(&self) -> usize {
        self.ws_client_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Decrement the WebSocket client count and return the new value.
    pub fn ws_disconnect(&self) -> usize {
        self.ws_client_count.fetch_sub(1, Ordering::Relaxed) - 1
    }
}
