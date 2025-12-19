use anyhow::Result;
use shared::{ItemMutation, Mutation};
use sqlx::{Row, SqlitePool, sqlite::SqlitePoolOptions};
use uuid::Uuid;

use crate::models::{DbItem, MutationRecord};

#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
}

impl Database {
    pub async fn new(database_url: &str) -> Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect(database_url)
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

        // Initialize default list if none exists
        self.ensure_default_list().await?;

        Ok(())
    }

    async fn ensure_default_list(&self) -> Result<()> {
        // Check if any lists exist
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM lists")
            .fetch_one(&self.pool)
            .await?;

        if count.0 == 0 {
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

            tracing::info!("✅ Created default list with id: {}", id);
        }

        Ok(())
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

    // Mutation log for CRDT sync (legacy ItemMutation - uses new schema)
    pub async fn log_mutation(
        &self,
        mutation: &ItemMutation,
        device_id: Option<String>,
    ) -> Result<()> {
        let mutation_type = match mutation {
            ItemMutation::Add(_) => "ItemAdd",
            ItemMutation::UpdateTitle { .. } => "ItemUpdateTitle",
            ItemMutation::SetComplete { .. } => "ItemSetComplete",
            ItemMutation::UpdatePosition { .. } => "ItemUpdatePosition",
            ItemMutation::Delete(_) => "ItemDelete",
        };

        let target_id = match mutation {
            ItemMutation::Add(item) => item.id,
            ItemMutation::UpdateTitle { id, .. } => *id,
            ItemMutation::SetComplete { id, .. } => *id,
            ItemMutation::UpdatePosition { id, .. } => *id,
            ItemMutation::Delete(id) => *id,
        };

        let list_id = match mutation {
            ItemMutation::Add(item) => Some(item.list_id),
            _ => None,
        };

        let data = serde_json::to_string(mutation)?;
        let timestamp = chrono::Utc::now().timestamp_millis();
        let device_id = device_id.unwrap_or_else(|| "unknown".to_string());
        let sequence_number = 0; // Legacy mutations don't have sequence numbers

        sqlx::query(
            r#"
            INSERT INTO mutations (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(mutation_type)
        .bind(target_id.to_string())
        .bind(list_id.map(|id| id.to_string()))
        .bind(data)
        .bind(timestamp)
        .bind(device_id)
        .bind(sequence_number)
        .execute(&self.pool)
        .await?;

        Ok(())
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

    /// Update an existing list (used by unified mutation system)
    #[allow(dead_code)]
    pub async fn update_list(&self, list: &crate::models::DbList) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE lists
            SET name = ?, position = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&list.name)
        .bind(list.position)
        .bind(list.updated_at)
        .bind(list.id.to_string())
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Delete a list with tombstone (used by unified mutation system)
    #[allow(dead_code)]
    pub async fn delete_list(&self, id: Uuid) -> Result<()> {
        // Check if it's the default list
        let list = self.get_list(id).await?;
        if let Some(l) = list
            && l.is_default
        {
            return Err(anyhow::anyhow!("Cannot delete default list"));
        }

        // Delete the list (CASCADE will handle items)
        sqlx::query("DELETE FROM lists WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        // Create tombstone
        let now = chrono::Utc::now().timestamp_millis();
        sqlx::query(
            r#"
            INSERT INTO deleted_lists (list_id, deleted_at)
            VALUES (?, ?)
            "#,
        )
        .bind(id.to_string())
        .bind(now)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn is_list_deleted(&self, list_id: Uuid) -> Result<bool> {
        let result: Option<(i64,)> =
            sqlx::query_as("SELECT deleted_at FROM deleted_lists WHERE list_id = ?")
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
    /// Part of the multi-list migration plan - not yet wired to handlers
    #[allow(dead_code)]
    pub async fn apply_mutation(
        &self,
        mutation: &Mutation,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;

        // Log mutation first (audit trail)
        self.log_unified_mutation(&mut tx, mutation, timestamp, device_id, sequence_number)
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

            Mutation::ListUpdateName { id, name } => {
                sqlx::query(
                    r#"
                    UPDATE lists
                    SET name = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(name)
                .bind(timestamp)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ListUpdatePosition { id, position } => {
                sqlx::query(
                    r#"
                    UPDATE lists
                    SET position = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(position)
                .bind(timestamp)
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

                tracing::info!(
                    "🗑️  Deleted list {} with CASCADE (tombstone created)",
                    list_id
                );
            }

            Mutation::ItemAdd(item) => {
                // Check tombstone: reject items for deleted lists
                let is_deleted: Option<(i64,)> =
                    sqlx::query_as("SELECT deleted_at FROM deleted_lists WHERE list_id = ?")
                        .bind(item.list_id.to_string())
                        .fetch_optional(&mut *tx)
                        .await?;

                if is_deleted.is_some() {
                    return Err(anyhow::anyhow!(
                        "Cannot add item to deleted list {}",
                        item.list_id
                    ));
                }

                // Verify list exists
                let list_exists: Option<(String,)> =
                    sqlx::query_as("SELECT id FROM lists WHERE id = ?")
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

            Mutation::ItemUpdateTitle { id, title } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET title = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(title)
                .bind(timestamp)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ItemSetComplete { id, completed } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET completed = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(*completed as i64)
                .bind(timestamp)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }

            Mutation::ItemUpdatePosition { id, position } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET position = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(position)
                .bind(timestamp)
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

    /// Log a unified mutation to the mutations table
    /// Part of the multi-list migration plan - not yet wired to handlers
    #[allow(dead_code)]
    async fn log_unified_mutation(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        mutation: &Mutation,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<()> {
        let mutation_type = mutation.mutation_type();
        let target_id = mutation.target_id();
        let list_id = mutation.list_id();
        let data = serde_json::to_string(mutation)?;

        sqlx::query(
            r#"
            INSERT INTO mutations (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(mutation_type)
        .bind(target_id.to_string())
        .bind(list_id.map(|id| id.to_string()))
        .bind(data)
        .bind(timestamp)
        .bind(device_id)
        .bind(sequence_number)
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    /// Get mutations since a given timestamp, ordered by (timestamp, device_id, sequence_number)
    /// Part of the multi-list migration plan - not yet wired to handlers
    #[allow(dead_code)]
    pub async fn get_mutations_since_unified(
        &self,
        timestamp: i64,
    ) -> Result<Vec<(Mutation, i64, String, i64)>> {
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
