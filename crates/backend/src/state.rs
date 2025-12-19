use shared::{ItemMutation, Mutation};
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
    pub legacy_mutation_tx: broadcast::Sender<ItemMutation>,
}

impl AppState {
    pub fn new(db: Database) -> Self {
        // Create broadcast channel for real-time mutation notifications
        // Buffer size of 100 mutations
        let (tx, _) = broadcast::channel(100);
        let (legacy_tx, _) = broadcast::channel(100);

        Self {
            db,
            mutation_tx: tx,
            legacy_mutation_tx: legacy_tx,
        }
    }

    /// Broadcast a unified mutation to all connected WebSocket clients
    pub fn broadcast_mutation(&self, mutation: Mutation) {
        // We don't care if there are no receivers
        let _ = self.mutation_tx.send(mutation);
    }

    /// Broadcast a legacy ItemMutation (for backward compatibility during migration)
    pub fn broadcast_legacy_mutation(&self, mutation: ItemMutation) {
        // We don't care if there are no receivers
        let _ = self.legacy_mutation_tx.send(mutation);
    }

    /// Subscribe to unified mutation broadcasts
    pub fn subscribe_mutations(&self) -> broadcast::Receiver<Mutation> {
        self.mutation_tx.subscribe()
    }

    /// Subscribe to legacy mutation broadcasts (for backward compatibility)
    pub fn subscribe_legacy_mutations(&self) -> broadcast::Receiver<ItemMutation> {
        self.legacy_mutation_tx.subscribe()
    }
}
