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
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS items (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                completed INTEGER NOT NULL DEFAULT 0,
                position REAL NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS mutations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                mutation_type TEXT NOT NULL,
                item_id TEXT NOT NULL,
                data TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                device_id TEXT
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_mutations_timestamp 
            ON mutations(timestamp)
            "#,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    // Items CRUD
    pub async fn get_all_items(&self) -> Result<Vec<DbItem>> {
        let items = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, title, completed, position, created_at, updated_at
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
            SELECT id, title, completed, position, created_at, updated_at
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
        sqlx::query(
            r#"
            INSERT INTO items (id, title, completed, position, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(item.id.to_string())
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
}
