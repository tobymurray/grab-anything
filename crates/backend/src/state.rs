use shared::ItemMutation;
use tokio::sync::broadcast;

use crate::db::Database;

/// Shared application state
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<ItemMutation>,
}

impl AppState {
    pub fn new(db: Database) -> Self {
        // Create broadcast channel for real-time mutation notifications
        // Buffer size of 100 mutations
        let (tx, _) = broadcast::channel(100);

        Self {
            db,
            mutation_tx: tx,
        }
    }

    /// Broadcast a mutation to all connected WebSocket clients
    pub fn broadcast_mutation(&self, mutation: ItemMutation) {
        // We don't care if there are no receivers
        let _ = self.mutation_tx.send(mutation);
    }

    /// Subscribe to mutation broadcasts
    pub fn subscribe_mutations(&self) -> broadcast::Receiver<ItemMutation> {
        self.mutation_tx.subscribe()
    }
}
