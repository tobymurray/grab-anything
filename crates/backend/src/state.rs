use shared::Mutation;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use tokio::sync::broadcast;
use tracing::warn;

use crate::db::Database;

/// Shared application state
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<Mutation>,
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

    /// Broadcast a unified mutation to all connected WebSocket clients.
    /// Increments the mutation counter and logs if the channel is under pressure.
    pub fn broadcast_mutation(&self, mutation: Mutation) {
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
        let _ = self.mutation_tx.send(mutation);
    }

    /// Subscribe to unified mutation broadcasts
    pub fn subscribe_mutations(&self) -> broadcast::Receiver<Mutation> {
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
