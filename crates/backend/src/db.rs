use anyhow::Result;
use shared::Mutation;
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::str::FromStr;
use uuid::Uuid;

use crate::models::{DbItem, DbList, MutationRecord};

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
}

impl Database {
    /// Get a reference to the underlying SQLite pool
    /// Used by capability verification to access the database
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn new(database_url: &str) -> Result<Self> {
        // Explicitly enable FK enforcement on every connection so that
        // ON DELETE CASCADE rules and FK constraints in the schema are active.
        // SQLx 0.8 sets this by default, but we make the intent explicit here
        // so it cannot be silently removed by a future library version change.
        let options = SqliteConnectOptions::from_str(database_url)?.foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;

        let db = Self { pool };
        db.run_migrations().await?;

        Ok(db)
    }

    async fn run_migrations(&self) -> Result<()> {
        // Create lists table
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS lists (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                position REAL NOT NULL,
                is_default INTEGER NOT NULL DEFAULT 0
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Enforce exactly one default list
        sqlx::query(
            r#"
            CREATE UNIQUE INDEX IF NOT EXISTS unique_default
            ON lists (is_default) WHERE is_default = 1
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Create items table with list_id FK
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS items (
                id TEXT PRIMARY KEY,
                list_id TEXT NOT NULL,
                title TEXT NOT NULL,
                completed INTEGER NOT NULL DEFAULT 0,
                position REAL NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                FOREIGN KEY (list_id) REFERENCES lists(id) ON DELETE CASCADE
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_items_list_id ON items (list_id)
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Unified mutation log
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS mutations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                mutation_type TEXT NOT NULL,
                target_id TEXT NOT NULL,
                list_id TEXT,
                data TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                device_id TEXT NOT NULL,
                sequence_number INTEGER NOT NULL
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_mutations_order
            ON mutations (timestamp ASC, device_id ASC, sequence_number ASC)
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_mutations_list_id
            ON mutations (list_id)
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Tombstones: prevent resurrection of deleted lists
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS deleted_lists (
                list_id TEXT PRIMARY KEY,
                deleted_at INTEGER NOT NULL
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Capability tokens table: stores hashed tokens for list access control
        // This enables capability-based security: possession of a token grants access
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS share_tokens (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                token_hash TEXT NOT NULL UNIQUE,
                list_id TEXT NOT NULL,
                permission TEXT NOT NULL CHECK(permission IN ('read', 'write')),
                created_at INTEGER NOT NULL,
                expires_at INTEGER,
                revoked_at INTEGER,
                created_by_device_id TEXT,
                FOREIGN KEY (list_id) REFERENCES lists(id) ON DELETE CASCADE
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Index for fast token lookup (used on every authenticated request)
        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_share_tokens_hash
            ON share_tokens (token_hash)
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Index for listing tokens by list_id
        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_share_tokens_list_id
            ON share_tokens (list_id)
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Note: Default list creation has been removed to prevent automatic
        // list creation on backend restart. Users should explicitly create lists.
        // The create_item endpoint will create a default list on-demand if needed.

        Ok(())
    }

    /// Ensures a default list exists (used by legacy create_item endpoint)
    /// Creates "My List" only when needed, not on every backend startup
    pub async fn ensure_default_list_for_legacy_api(&self) -> Result<DbList> {
        // Try to get existing default list
        match self.get_default_list().await {
            Ok(list) => return Ok(list),
            Err(_) => {
                // No default list exists - create one
            }
        }

        // Create default list
        let id = Uuid::new_v4();
        let now = chrono::Utc::now().timestamp_millis();

        sqlx::query(
            r#"
            INSERT INTO lists (id, name, created_at, updated_at, position, is_default)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(id.to_string())
        .bind("My List")
        .bind(now)
        .bind(now)
        .bind(1.0)
        .bind(1) // is_default = true
        .execute(&self.pool)
        .await?;

        tracing::info!("✅ Created default list on-demand with id: {}", id);

        self.get_list(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Failed to retrieve newly created list"))
    }

    // Items CRUD
    pub async fn get_all_items(&self) -> Result<Vec<DbItem>> {
        let items = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, list_id, title, completed, position, created_at, updated_at
            FROM items
            ORDER BY position ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(items)
    }

    pub async fn get_item(&self, id: Uuid) -> Result<Option<DbItem>> {
        let item = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, list_id, title, completed, position, created_at, updated_at
            FROM items
            WHERE id = ?
            "#,
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?;

        Ok(item)
    }

    pub async fn create_item(&self, item: &DbItem) -> Result<()> {
        // Check if list exists and is not deleted
        if self.is_list_deleted(item.list_id).await? {
            return Err(anyhow::anyhow!("Cannot add item to deleted list"));
        }

        sqlx::query(
            r#"
            INSERT INTO items (id, list_id, title, completed, position, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(item.id.to_string())
        .bind(item.list_id.to_string())
        .bind(&item.title)
        .bind(item.completed as i64)
        .bind(item.position)
        .bind(item.created_at)
        .bind(item.updated_at)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn update_item(&self, item: &DbItem) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE items
            SET title = ?, completed = ?, position = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&item.title)
        .bind(item.completed as i64)
        .bind(item.position)
        .bind(item.updated_at)
        .bind(item.id.to_string())
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn delete_item(&self, id: Uuid) -> Result<()> {
        sqlx::query(
            r#"
            DELETE FROM items WHERE id = ?
            "#,
        )
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Return the list_id for an item. Used to route broadcast messages for item
    /// mutations that don't embed their list_id (ItemDelete, ItemUpdateTitle, etc.).
    /// Must be called BEFORE the item is deleted; returns None if the item is not found.
    pub async fn get_item_list_id(&self, item_id: Uuid) -> Result<Option<Uuid>> {
        let row = sqlx::query(
            r#"
            SELECT list_id FROM items WHERE id = ?
            "#,
        )
        .bind(item_id.to_string())
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(row) => {
                use sqlx::Row;
                let list_id_str: String = row.try_get("list_id")?;
                Ok(Some(Uuid::parse_str(&list_id_str)?))
            }
            None => Ok(None),
        }
    }

    pub async fn get_mutations_since(&self, timestamp: i64) -> Result<Vec<MutationRecord>> {
        let records = sqlx::query_as::<_, MutationRecord>(
            r#"
            SELECT id, mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number
            FROM mutations
            WHERE timestamp > ?
            ORDER BY timestamp ASC, device_id ASC, sequence_number ASC
            "#,
        )
        .bind(timestamp)
        .fetch_all(&self.pool)
        .await?;

        Ok(records)
    }

    // List operations
    pub async fn get_all_lists(&self) -> Result<Vec<crate::models::DbList>> {
        let lists = sqlx::query_as::<_, crate::models::DbList>(
            r#"
            SELECT id, name, created_at, updated_at, position, is_default
            FROM lists
            ORDER BY position ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(lists)
    }

    pub async fn get_list(&self, id: Uuid) -> Result<Option<crate::models::DbList>> {
        let list = sqlx::query_as::<_, crate::models::DbList>(
            r#"
            SELECT id, name, created_at, updated_at, position, is_default
            FROM lists
            WHERE id = ?
            "#,
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?;

        Ok(list)
    }

    pub async fn get_default_list(&self) -> Result<crate::models::DbList> {
        let list = sqlx::query_as::<_, crate::models::DbList>(
            r#"
            SELECT id, name, created_at, updated_at, position, is_default
            FROM lists
            WHERE is_default = 1
            "#,
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(list)
    }

    pub async fn create_list(&self, list: &crate::models::DbList) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO lists (id, name, created_at, updated_at, position, is_default)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(list.id.to_string())
        .bind(&list.name)
        .bind(list.created_at)
        .bind(list.updated_at)
        .bind(list.position)
        .bind(list.is_default as i64)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn is_list_deleted(&self, list_id: Uuid) -> Result<bool> {
        let result: Option<(i64,)> = sqlx::query_as("SELECT deleted_at FROM deleted_lists WHERE list_id = ?")
            .bind(list_id.to_string())
            .fetch_optional(&self.pool)
            .await?;

        Ok(result.is_some())
    }

    pub async fn get_items_for_list(&self, list_id: Uuid) -> Result<Vec<DbItem>> {
        let items = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, list_id, title, completed, position, created_at, updated_at
            FROM items
            WHERE list_id = ?
            ORDER BY position ASC
            "#,
        )
        .bind(list_id.to_string())
        .fetch_all(&self.pool)
        .await?;

        Ok(items)
    }

    /// Apply a unified mutation with proper logging, cascade deletes, and tombstone checking
    pub async fn apply_mutation(
        &self,
        mutation: &Mutation,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;

        // For item update/delete mutations, resolve the list_id from the DB before logging.
        // The item still exists at this point (log is written before the actual mutation),
        // so the lookup is safe. This ensures all mutation log rows carry a non-NULL list_id.
        let resolved_list_id: Option<Uuid> = match mutation {
            Mutation::ItemUpdateTitle { id, .. }
            | Mutation::ItemSetComplete { id, .. }
            | Mutation::ItemUpdatePosition { id, .. }
            | Mutation::ItemDelete(id) => {
                let row: Option<(String,)> = sqlx::query_as("SELECT list_id FROM items WHERE id = ?")
                    .bind(id.to_string())
                    .fetch_optional(&mut *tx)
                    .await?;
                row.and_then(|(s,)| Uuid::parse_str(&s).ok())
            }
            _ => mutation.list_id(),
        };

        // Log mutation first (audit trail)
        self.log_unified_mutation_tx(
            &mut tx,
            mutation,
            resolved_list_id,
            timestamp,
            device_id,
            sequence_number,
        )
        .await?;

        // Apply mutation to appropriate table
        match mutation {
            Mutation::ListAdd(list) => {
                sqlx::query(
                    r#"
                    INSERT OR IGNORE INTO lists (id, name, created_at, updated_at, position, is_default)
                    VALUES (?, ?, ?, ?, ?, ?)
                    "#,
                )
                .bind(list.id.to_string())
                .bind(&list.name)
                .bind(list.created_at)
                .bind(list.updated_at)
                .bind(list.position)
                .bind(list.is_default as i64)
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ListUpdateName { id, name, updated_at } => {
                sqlx::query(
                    r#"
                    UPDATE lists
                    SET name = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(name)
                .bind(updated_at)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ListUpdatePosition {
                id,
                position,
                updated_at,
            } => {
                sqlx::query(
                    r#"
                    UPDATE lists
                    SET position = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(position)
                .bind(updated_at)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ListDelete(list_id) => {
                // Check if it's the default list
                let is_default: Option<(i64,)> =
                    sqlx::query_as("SELECT is_default FROM lists WHERE id = ? AND is_default = 1")
                        .bind(list_id.to_string())
                        .fetch_optional(&mut *tx)
                        .await?;

                if is_default.is_some() {
                    return Err(anyhow::anyhow!("Cannot delete default list"));
                }

                // Check if already deleted (idempotency via tombstone)
                let tombstone: Option<(i64,)> =
                    sqlx::query_as("SELECT deleted_at FROM deleted_lists WHERE list_id = ?")
                        .bind(list_id.to_string())
                        .fetch_optional(&mut *tx)
                        .await?;

                if tombstone.is_some() {
                    // Already deleted, idempotent no-op
                    tx.commit().await?;
                    return Ok(());
                }

                // Delete the list (CASCADE handles items via FK constraint)
                sqlx::query("DELETE FROM lists WHERE id = ?")
                    .bind(list_id.to_string())
                    .execute(&mut *tx)
                    .await?;

                // Create tombstone to prevent resurrection
                sqlx::query(
                    r#"
                    INSERT INTO deleted_lists (list_id, deleted_at)
                    VALUES (?, ?)
                    "#,
                )
                .bind(list_id.to_string())
                .bind(timestamp)
                .execute(&mut *tx)
                .await?;

                tracing::info!("🗑️  Deleted list {} with CASCADE (tombstone created)", list_id);
            }

            Mutation::ItemAdd(item) => {
                // Check tombstone: reject items for deleted lists
                let is_deleted: Option<(i64,)> =
                    sqlx::query_as("SELECT deleted_at FROM deleted_lists WHERE list_id = ?")
                        .bind(item.list_id.to_string())
                        .fetch_optional(&mut *tx)
                        .await?;

                if is_deleted.is_some() {
                    return Err(anyhow::anyhow!("Cannot add item to deleted list {}", item.list_id));
                }

                // Verify list exists
                let list_exists: Option<(String,)> = sqlx::query_as("SELECT id FROM lists WHERE id = ?")
                    .bind(item.list_id.to_string())
                    .fetch_optional(&mut *tx)
                    .await?;

                if list_exists.is_none() {
                    return Err(anyhow::anyhow!("List {} does not exist", item.list_id));
                }

                // Insert item (idempotent: OR IGNORE on duplicate ID)
                sqlx::query(
                    r#"
                    INSERT OR IGNORE INTO items (id, list_id, title, completed, position, created_at, updated_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?)
                    "#,
                )
                .bind(item.id.to_string())
                .bind(item.list_id.to_string())
                .bind(&item.title)
                .bind(item.completed as i64)
                .bind(item.position)
                .bind(shared::current_timestamp_ms())
                .bind(item.updated_at)
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ItemUpdateTitle { id, title, updated_at } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET title = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(title)
                .bind(updated_at)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ItemSetComplete {
                id,
                completed,
                updated_at,
            } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET completed = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(*completed as i64)
                .bind(updated_at)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ItemUpdatePosition {
                id,
                position,
                updated_at,
            } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET position = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(position)
                .bind(updated_at)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ItemDelete(id) => {
                sqlx::query("DELETE FROM items WHERE id = ?")
                    .bind(id.to_string())
                    .execute(&mut *tx)
                    .await?;
            }
        }

        tx.commit().await?;
        Ok(())
    }

    /// Log a unified mutation to the mutations table (standalone, outside a transaction).
    ///
    /// `list_id` must be supplied by the caller. For list mutations and `ItemAdd` the
    /// list_id is available from the mutation itself; for item update/delete the caller
    /// should pass the item's list_id (resolved before any deletion takes place).
    pub async fn log_unified_mutation(
        &self,
        mutation: &Mutation,
        list_id: Option<Uuid>,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<()> {
        let mutation_type = mutation.mutation_type();
        let target_id = mutation.target_id();
        let data = serde_json::to_string(mutation)?;

        sqlx::query(
            r#"
            INSERT INTO mutations (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(mutation_type)
        .bind(target_id.to_string())
        .bind(list_id.map(|id: Uuid| id.to_string()))
        .bind(data)
        .bind(timestamp)
        .bind(device_id)
        .bind(sequence_number)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Log a unified mutation within an existing transaction.
    ///
    /// `resolved_list_id` overrides the list_id embedded in the mutation.  Callers
    /// that have already done a DB lookup (e.g. for item update/delete mutations
    /// that don't carry a list_id) pass the pre-resolved value here.
    async fn log_unified_mutation_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        mutation: &Mutation,
        resolved_list_id: Option<Uuid>,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<()> {
        let mutation_type = mutation.mutation_type();
        let target_id = mutation.target_id();
        let list_id = resolved_list_id;
        let data = serde_json::to_string(mutation)?;

        sqlx::query(
            r#"
            INSERT INTO mutations (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(mutation_type)
        .bind(target_id.to_string())
        .bind(list_id.map(|id: Uuid| id.to_string()))
        .bind(data)
        .bind(timestamp)
        .bind(device_id)
        .bind(sequence_number)
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    /// Get mutations for a specific list since a given timestamp.
    ///
    /// Because all mutation log rows now carry a non-NULL `list_id` (resolved
    /// during `apply_mutation`), this query correctly filters to only the
    /// mutations that affect the requested list.
    pub async fn get_mutations_since_unified_for_list(
        &self,
        timestamp: i64,
        list_id: Uuid,
    ) -> Result<Vec<(Mutation, i64, String, i64)>> {
        let records = sqlx::query(
            r#"
            SELECT data, timestamp, device_id, sequence_number
            FROM mutations
            WHERE timestamp > ? AND list_id = ?
            ORDER BY timestamp ASC, device_id ASC, sequence_number ASC
            "#,
        )
        .bind(timestamp)
        .bind(list_id.to_string())
        .fetch_all(&self.pool)
        .await?;

        let mut mutations = Vec::new();
        for record in records {
            let data: String = record.try_get("data")?;
            let ts: i64 = record.try_get("timestamp")?;
            let device_id: String = record.try_get("device_id")?;
            let sequence_number: i64 = record.try_get("sequence_number")?;

            let mutation: Mutation = serde_json::from_str(&data)?;
            mutations.push((mutation, ts, device_id, sequence_number));
        }

        Ok(mutations)
    }

    /// Get mutations since a given timestamp, ordered by (timestamp, device_id, sequence_number)
    pub async fn get_mutations_since_unified(&self, timestamp: i64) -> Result<Vec<(Mutation, i64, String, i64)>> {
        let records = sqlx::query(
            r#"
            SELECT data, timestamp, device_id, sequence_number
            FROM mutations
            WHERE timestamp > ?
            ORDER BY timestamp ASC, device_id ASC, sequence_number ASC
            "#,
        )
        .bind(timestamp)
        .fetch_all(&self.pool)
        .await?;

        let mut mutations = Vec::new();
        for record in records {
            let data: String = record.try_get("data")?;
            let timestamp: i64 = record.try_get("timestamp")?;
            let device_id: String = record.try_get("device_id")?;
            let sequence_number: i64 = record.try_get("sequence_number")?;

            let mutation: Mutation = serde_json::from_str(&data)?;
            mutations.push((mutation, timestamp, device_id, sequence_number));
        }

        Ok(mutations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::{Item, List, Mutation};
    use uuid::Uuid;

    /// Helper to create an in-memory SQLite database for testing
    async fn create_test_db() -> Database {
        Database::new(":memory:").await.expect("Failed to create test database")
    }

    #[tokio::test]
    async fn test_list_must_exist_before_items() {
        let db = create_test_db().await;
        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();

        // Try to add an item BEFORE the list exists
        let item_mutation = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        let result = db.apply_mutation(&item_mutation, 100, "test-device", 0).await;

        // Should fail with foreign key error
        assert!(
            result.is_err(),
            "Adding item before list should fail with foreign key error"
        );
        assert!(
            result.unwrap_err().to_string().contains("does not exist"),
            "Error should mention list does not exist"
        );
    }

    #[tokio::test]
    async fn test_dependency_ordered_sync_succeeds() {
        let db = create_test_db().await;
        let list_id = Uuid::new_v4();
        let item1_id = Uuid::new_v4();
        let item2_id = Uuid::new_v4();

        // Simulate client sending dependency-ordered mutations
        let mutations = [
            // Step 1: Create the list FIRST
            Mutation::ListAdd(List {
                id: list_id,
                name: "Shopping".to_string(),
                created_at: 100,
                updated_at: 100,
                position: 1.0,
                is_default: false,
            }),
            // Step 2: Add items AFTER list exists
            Mutation::ItemAdd(Item {
                id: item1_id,
                list_id,
                title: "Milk".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 101,
            }),
            Mutation::ItemAdd(Item {
                id: item2_id,
                list_id,
                title: "Eggs".to_string(),
                completed: false,
                position: 2.0,
                updated_at: 102,
            }),
            // Step 3: Update items
            Mutation::ItemSetComplete {
                id: item1_id,
                completed: true,
                updated_at: 103,
            },
            Mutation::ItemUpdateTitle {
                id: item2_id,
                title: "Dozen Eggs".to_string(),
                updated_at: 104,
            },
        ];

        // Apply mutations in order (simulating sync handler)
        for (idx, mutation) in mutations.iter().enumerate() {
            let timestamp = 100 + idx as i64;
            let result = db.apply_mutation(mutation, timestamp, "test-device", idx as i64).await;

            assert!(
                result.is_ok(),
                "Mutation {} ({}) should succeed: {:?}",
                idx,
                mutation.mutation_type(),
                result.err()
            );
        }

        // Verify final state
        let lists = db.get_all_lists().await.unwrap();
        assert_eq!(lists.len(), 1, "Should have 1 list (no default list auto-created)");

        let list = db.get_list(list_id).await.unwrap();
        assert!(list.is_some(), "List should exist");
        assert_eq!(list.unwrap().name, "Shopping");

        let items = db.get_items_for_list(list_id).await.unwrap();
        assert_eq!(items.len(), 2, "Should have 2 items");

        // Check item 1 (completed)
        let item1 = items.iter().find(|i| i.id == item1_id).unwrap();
        assert_eq!(item1.title, "Milk");
        assert!(item1.completed, "Item 1 should be completed");

        // Check item 2 (updated title)
        let item2 = items.iter().find(|i| i.id == item2_id).unwrap();
        assert_eq!(item2.title, "Dozen Eggs", "Item 2 title should be updated");
        assert!(!item2.completed);
    }

    #[tokio::test]
    async fn test_out_of_order_mutations_fail() {
        let db = create_test_db().await;
        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();

        // Simulate client sending mutations OUT OF ORDER (bug scenario)
        let item_add = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: 1.0,
            updated_at: 100,
        });

        // Apply item BEFORE list exists - should FAIL
        let result = db.apply_mutation(&item_add, 100, "test-device", 0).await;

        assert!(result.is_err(), "Out-of-order sync should fail with foreign key error");

        // Now add the list
        let list_add = Mutation::ListAdd(List {
            id: list_id,
            name: "Shopping".to_string(),
            created_at: 100,
            updated_at: 100,
            position: 1.0,
            is_default: false,
        });

        let result = db.apply_mutation(&list_add, 101, "test-device", 1).await;
        assert!(result.is_ok(), "List creation should succeed");

        // But the item was never created
        let items = db.get_items_for_list(list_id).await.unwrap();
        assert_eq!(items.len(), 0, "Item should not exist due to failed insertion");
    }

    #[tokio::test]
    async fn test_idempotent_mutations() {
        let db = create_test_db().await;
        let list_id = Uuid::new_v4();

        let list_mutation = Mutation::ListAdd(List {
            id: list_id,
            name: "Test".to_string(),
            created_at: 100,
            updated_at: 100,
            position: 1.0,
            is_default: false,
        });

        // Apply the same mutation 3 times
        for i in 0..3 {
            let result = db.apply_mutation(&list_mutation, 100, "test-device", i).await;
            assert!(result.is_ok(), "Idempotent mutation {} should succeed", i);
        }

        // Should still have only 1 list (no default list auto-created)
        let lists = db.get_all_lists().await.unwrap();
        assert_eq!(
            lists.len(),
            1,
            "Applying same ListAdd 3 times should only create 1 list"
        );
    }

    #[tokio::test]
    async fn test_delete_list_cascades_to_items() {
        let db = create_test_db().await;
        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();

        // Create list and item
        let mutations = [
            Mutation::ListAdd(List {
                id: list_id,
                name: "Shopping".to_string(),
                created_at: 100,
                updated_at: 100,
                position: 1.0,
                is_default: false,
            }),
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Milk".to_string(),
                completed: false,
                position: 1.0,
                updated_at: 100,
            }),
        ];

        for (idx, mutation) in mutations.iter().enumerate() {
            db.apply_mutation(mutation, 100 + idx as i64, "test-device", idx as i64)
                .await
                .unwrap();
        }

        // Verify both exist
        assert!(db.get_list(list_id).await.unwrap().is_some());
        assert_eq!(db.get_items_for_list(list_id).await.unwrap().len(), 1);

        // Delete the list
        let delete_mutation = Mutation::ListDelete(list_id);
        db.apply_mutation(&delete_mutation, 200, "test-device", 2)
            .await
            .unwrap();

        // List should be deleted
        assert!(db.get_list(list_id).await.unwrap().is_none(), "List should be deleted");

        // Items should be CASCADE deleted
        assert_eq!(
            db.get_items_for_list(list_id).await.unwrap().len(),
            0,
            "Items should be cascade deleted"
        );

        // Tombstone should exist
        assert!(
            db.is_list_deleted(list_id).await.unwrap(),
            "Tombstone should prevent resurrection"
        );
    }

    // ── FK enforcement (raw-SQL level) ───────────────────────────────────────
    //
    // The next two tests bypass apply_mutation's manual checks and hit the
    // SQLite FK constraint directly.  They would FAIL if PRAGMA foreign_keys
    // were OFF — i.e. if the connection option were removed or overridden.

    /// Raw INSERT of an item with a non-existent list_id must be rejected by
    /// SQLite's FK constraint.  Without `PRAGMA foreign_keys = ON` the insert
    /// would silently succeed, leaving an orphaned row.
    #[tokio::test]
    async fn test_fk_enforcement_rejects_orphan_item_insert() {
        let db = create_test_db().await;
        let missing_list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();
        let now = 1_000_000i64;

        let result = sqlx::query(
            r#"
            INSERT INTO items (id, list_id, title, completed, position, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(item_id.to_string())
        .bind(missing_list_id.to_string())
        .bind("Orphan")
        .bind(0i64)
        .bind(1.0f64)
        .bind(now)
        .bind(now)
        .execute(db.pool())
        .await;

        assert!(
            result.is_err(),
            "Raw INSERT into items with a non-existent list_id must fail \
             when PRAGMA foreign_keys = ON"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("FOREIGN KEY") || err.contains("foreign key"),
            "Error should be a FK violation, got: {err}"
        );
    }

    /// Raw DELETE of a list must cascade to its items when
    /// `PRAGMA foreign_keys = ON`.  Without the pragma the items would be left
    /// as orphaned rows.
    #[tokio::test]
    async fn test_fk_enforcement_cascade_deletes_items_on_raw_delete() {
        let db = create_test_db().await;
        let list_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();
        let now = 1_000_000i64;

        // Create the list directly.
        sqlx::query(
            "INSERT INTO lists (id, name, created_at, updated_at, position, is_default)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(list_id.to_string())
        .bind("Test List")
        .bind(now)
        .bind(now)
        .bind(1.0f64)
        .bind(0i64)
        .execute(db.pool())
        .await
        .unwrap();

        // Create an item in that list directly.
        sqlx::query(
            "INSERT INTO items (id, list_id, title, completed, position, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(item_id.to_string())
        .bind(list_id.to_string())
        .bind("Item")
        .bind(0i64)
        .bind(1.0f64)
        .bind(now)
        .bind(now)
        .execute(db.pool())
        .await
        .unwrap();

        // Verify item exists.
        let before = db.get_items_for_list(list_id).await.unwrap();
        assert_eq!(before.len(), 1, "Item should exist before list deletion");

        // Delete the list with a raw DELETE (no apply_mutation wrapper).
        sqlx::query("DELETE FROM lists WHERE id = ?")
            .bind(list_id.to_string())
            .execute(db.pool())
            .await
            .unwrap();

        // The ON DELETE CASCADE on items.list_id must have removed the item.
        let after = db.get_items_for_list(list_id).await.unwrap();
        assert_eq!(
            after.len(),
            0,
            "ON DELETE CASCADE must remove items when their parent list is deleted; \
             got {} item(s) — this means PRAGMA foreign_keys is OFF",
            after.len()
        );
    }
}
