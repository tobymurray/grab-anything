use anyhow::Result;
use shared::ItemMutation;
use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};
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

    // Mutation log for CRDT sync
    pub async fn log_mutation(
        &self,
        mutation: &ItemMutation,
        device_id: Option<String>,
    ) -> Result<()> {
        let mutation_type = match mutation {
            ItemMutation::Add(_) => "add",
            ItemMutation::UpdateTitle { .. } => "update_title",
            ItemMutation::SetComplete { .. } => "set_complete",
            ItemMutation::UpdatePosition { .. } => "update_position",
            ItemMutation::Delete(_) => "delete",
        };

        let item_id = match mutation {
            ItemMutation::Add(item) => item.id,
            ItemMutation::UpdateTitle { id, .. } => *id,
            ItemMutation::SetComplete { id, .. } => *id,
            ItemMutation::UpdatePosition { id, .. } => *id,
            ItemMutation::Delete(id) => *id,
        };

        let data = serde_json::to_string(mutation)?;
        let timestamp = chrono::Utc::now().timestamp_millis();

        sqlx::query(
            r#"
            INSERT INTO mutations (mutation_type, item_id, data, timestamp, device_id)
            VALUES (?, ?, ?, ?, ?)
            "#,
        )
        .bind(mutation_type)
        .bind(item_id.to_string())
        .bind(data)
        .bind(timestamp)
        .bind(device_id)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn get_mutations_since(&self, timestamp: i64) -> Result<Vec<MutationRecord>> {
        let records = sqlx::query_as::<_, MutationRecord>(
            r#"
            SELECT id, mutation_type, item_id, data, timestamp, device_id
            FROM mutations
            WHERE timestamp > ?
            ORDER BY timestamp ASC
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

    pub async fn delete_list(&self, id: Uuid) -> Result<()> {
        // Check if it's the default list
        let list = self.get_list(id).await?;
        if let Some(l) = list {
            if l.is_default {
                return Err(anyhow::anyhow!("Cannot delete default list"));
            }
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
}
