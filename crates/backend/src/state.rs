use shared::Mutation;
use tokio::sync::broadcast;

use crate::db::Database;

/// Metadata for a mutation (timestamp, device_id, sequence_number)
/// Reserved for future use when HTTP sync is migrated to unified mutations
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct MutationWithMetadata {
    pub mutation: Mutation,
    pub timestamp: i64,
    pub device_id: String,
    pub sequence_number: i64,
}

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
