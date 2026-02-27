use shared::Mutation;
use tokio::sync::broadcast;

use crate::db::Database;

/// Shared application state
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<Mutation>,
}

impl AppState {
    pub fn new(db: Database) -> Self {
        // Create broadcast channel for real-time mutation notifications.
        // Buffer size of 1000: large enough to absorb bursts without dropping
        // messages to lagged clients. Clients that still lag receive a
        // ResyncRequired message and recover via HTTP sync.
        let (tx, _) = broadcast::channel(1000);

        Self { db, mutation_tx: tx }
    }

    /// Broadcast a unified mutation to all connected WebSocket clients
    pub fn broadcast_mutation(&self, mutation: Mutation) {
        // We don't care if there are no receivers
        let _ = self.mutation_tx.send(mutation);
    }

    /// Subscribe to unified mutation broadcasts
    pub fn subscribe_mutations(&self) -> broadcast::Receiver<Mutation> {
        self.mutation_tx.subscribe()
    }
}
