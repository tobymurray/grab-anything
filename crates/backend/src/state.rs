use tokio::sync::broadcast;

use crate::{db::Database, models::Mutation};

/// Shared application state
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<Mutation>,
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
    pub fn broadcast_mutation(&self, mutation: Mutation) {
        // We don't care if there are no receivers
        let _ = self.mutation_tx.send(mutation);
    }

    /// Subscribe to mutation broadcasts
    pub fn subscribe_mutations(&self) -> broadcast::Receiver<Mutation> {
        self.mutation_tx.subscribe()
    }
}
