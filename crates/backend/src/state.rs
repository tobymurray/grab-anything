use shared::Mutation;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use tokio::sync::broadcast;
use tracing::warn;
use uuid::Uuid;

use crate::db::Database;

/// Shared application state
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    /// Broadcast channel for real-time mutation notifications.
    ///
    /// Each message is `(list_id, mutation)`. WebSocket clients filter by their
    /// authorized list_ids (enforced in Phase 6.3). In Phase 6.1 the list_id is
    /// carried but not yet filtered on the receiver side.
    pub mutation_tx: broadcast::Sender<(Uuid, Mutation)>,
    /// Number of currently connected WebSocket clients.
    pub ws_client_count: Arc<AtomicUsize>,
    /// Total mutations broadcast since server start (monotonically increasing).
    pub mutation_count: Arc<AtomicU64>,
}

impl AppState {
    pub fn new(db: Database) -> Self {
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
        }
    }

    /// Broadcast a mutation scoped to a specific list.
    ///
    /// The `list_id` is carried in the broadcast envelope so that WebSocket
    /// clients can filter to only the lists they are authorized for (6.3).
    pub fn broadcast_to_list(&self, list_id: Uuid, mutation: Mutation) {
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
        let _ = self.mutation_tx.send((list_id, mutation));
    }

    /// Subscribe to mutation broadcasts. Yields `(list_id, mutation)` pairs.
    pub fn subscribe_mutations(&self) -> broadcast::Receiver<(Uuid, Mutation)> {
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
