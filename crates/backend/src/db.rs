use anyhow::Result;
use shared::{Mutation, Snapshot};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::str::FromStr;
use uuid::Uuid;

use crate::models::DbItem;

/// Retention can empty the log, so the floor counts too: a reused number would hide the new mutation from
/// every device already past it.
const LIST_HEAD: &str = "SELECT MAX(COALESCE((SELECT MAX(list_seq) FROM mutations WHERE list_id = ?1), 0), \
                                COALESCE((SELECT compaction_floor FROM lists WHERE id = ?1), 0))";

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
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;

        let db = Self { pool };
        db.migrate().await?;

        Ok(db)
    }

    /// Creates or upgrades the schema; safe to call on an already-migrated database.
    pub async fn migrate(&self) -> Result<()> {
        // Create lists table
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS lists (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                position TEXT NOT NULL,
                is_default INTEGER NOT NULL DEFAULT 0,
                compaction_floor INTEGER NOT NULL DEFAULT 0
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
                position TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                notes TEXT NOT NULL DEFAULT '',
                title_updated_at INTEGER NOT NULL DEFAULT 0,
                completed_updated_at INTEGER NOT NULL DEFAULT 0,
                notes_updated_at INTEGER NOT NULL DEFAULT 0,
                position_updated_at INTEGER NOT NULL DEFAULT 0,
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
                sequence_number INTEGER NOT NULL,
                list_seq INTEGER NOT NULL DEFAULT 0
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

        self.add_column_if_missing("mutations", "list_seq", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("lists", "compaction_floor", "INTEGER NOT NULL DEFAULT 0")
            .await?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_mutations_list_seq
            ON mutations (list_id, list_seq)
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_mutations_target
            ON mutations (mutation_type, target_id, id)
            "#,
        )
        .execute(&self.pool)
        .await?;

        self.add_notes_and_field_times().await?;
        self.convert_numeric_positions_to_keys().await?;
        self.detach_share_tokens_from_lists().await?;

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

        // Kept apart from the log, which is pruned. An id only counts in its own list: ids are chosen by
        // clients, and a token covers one list.
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS deleted_items (
                list_id TEXT NOT NULL,
                item_id TEXT NOT NULL,
                PRIMARY KEY (list_id, item_id),
                FOREIGN KEY (list_id) REFERENCES lists(id) ON DELETE CASCADE
            ) WITHOUT ROWID
            "#,
        )
        .execute(&self.pool)
        .await?;

        // For databases from before this table. An item that came back by then is in use, so it stays.
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO deleted_items (list_id, item_id)
            SELECT list_id, target_id FROM mutations
            WHERE mutation_type = 'ItemDelete'
              AND list_id IN (SELECT id FROM lists)
              AND NOT EXISTS (SELECT 1 FROM items WHERE id = target_id AND items.list_id = mutations.list_id)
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
                created_by_device_id TEXT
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

    async fn add_column_if_missing(&self, table: &str, column: &str, definition: &str) -> Result<()> {
        let columns = sqlx::query(sqlx::AssertSqlSafe(format!("PRAGMA table_info({table})")))
            .fetch_all(&self.pool)
            .await?;
        let present = columns
            .iter()
            .any(|row| row.try_get::<String, _>("name").map(|n| n == column).unwrap_or(false));
        if !present {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            )))
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// Items used to have no notes and a single `updated_at` for the whole row. Add the columns
    /// and date every field of an existing item to that `updated_at`.
    ///
    /// The log still holds updates the old whole-row rule rejected, which a client replaying
    /// them field by field would accept, so clients that are behind are made to resync from a
    /// snapshot instead. Everything happens in one transaction: a crash part-way leaves the
    /// old schema, and the next start tries again.
    async fn add_notes_and_field_times(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let (migrated,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM pragma_table_info('items') WHERE name = 'title_updated_at'")
                .fetch_one(&mut *tx)
                .await?;
        if migrated > 0 {
            return Ok(());
        }
        for statement in [
            "ALTER TABLE items ADD COLUMN notes TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE items ADD COLUMN title_updated_at INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE items ADD COLUMN completed_updated_at INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE items ADD COLUMN notes_updated_at INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE items ADD COLUMN position_updated_at INTEGER NOT NULL DEFAULT 0",
            "UPDATE items SET title_updated_at = updated_at, completed_updated_at = updated_at,
                              notes_updated_at = updated_at, position_updated_at = updated_at",
            "UPDATE lists SET compaction_floor = MAX(compaction_floor,
                 (SELECT COALESCE(MAX(list_seq), 0) FROM mutations WHERE list_id = lists.id))",
        ] {
            sqlx::query(statement).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        tracing::info!("Migrated items to per-field timestamps and notes");
        Ok(())
    }

    /// Tokens used to be cascade-deleted with their list, which made "deleted" indistinguishable
    /// from "revoked"; rebuild the table without the foreign key if an old database still has it.
    async fn detach_share_tokens_from_lists(&self) -> Result<()> {
        let fks = sqlx::query("PRAGMA foreign_key_list(share_tokens)")
            .fetch_all(&self.pool)
            .await?;
        if fks.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("ALTER TABLE share_tokens RENAME TO share_tokens_old")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            r#"
            CREATE TABLE share_tokens (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                token_hash TEXT NOT NULL UNIQUE,
                list_id TEXT NOT NULL,
                permission TEXT NOT NULL CHECK(permission IN ('read', 'write')),
                created_at INTEGER NOT NULL,
                expires_at INTEGER,
                revoked_at INTEGER,
                created_by_device_id TEXT
            )
            "#,
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"
            INSERT INTO share_tokens (id, token_hash, list_id, permission, created_at, expires_at, revoked_at, created_by_device_id)
            SELECT id, token_hash, list_id, permission, created_at, expires_at, revoked_at, created_by_device_id
            FROM share_tokens_old
            "#,
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("DROP TABLE share_tokens_old").execute(&mut *tx).await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_share_tokens_hash ON share_tokens (token_hash)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_share_tokens_list_id ON share_tokens (list_id)")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Databases written before positions became order keys hold numbers; give every row of
    /// a table (per list, for items) that has any non-key position a key preserving the order.
    pub async fn convert_numeric_positions_to_keys(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;

        let list_rows = sqlx::query(
            "SELECT id, CAST(position AS TEXT) AS position FROM lists ORDER BY CAST(position AS REAL), position",
        )
        .fetch_all(&mut *tx)
        .await?;
        if list_rows
            .iter()
            .any(|row| !shared::fractional::is_valid_key(&row.try_get::<String, _>("position").unwrap_or_default()))
        {
            let keys = shared::fractional::keys_between(None, None, list_rows.len())?;
            for (row, key) in list_rows.iter().zip(keys) {
                let id: String = row.try_get("id")?;
                sqlx::query("UPDATE lists SET position = ? WHERE id = ?")
                    .bind(key)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }

        let list_ids: Vec<String> = sqlx::query("SELECT DISTINCT list_id FROM items")
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|row| row.try_get::<String, _>("list_id"))
            .collect::<Result<_, _>>()?;
        for list_id in list_ids {
            let item_rows = sqlx::query(
                "SELECT id, CAST(position AS TEXT) AS position FROM items WHERE list_id = ? ORDER BY CAST(position AS REAL), position",
            )
            .bind(&list_id)
            .fetch_all(&mut *tx)
            .await?;
            let all_keys = item_rows
                .iter()
                .all(|row| shared::fractional::is_valid_key(&row.try_get::<String, _>("position").unwrap_or_default()));
            if all_keys {
                continue;
            }
            let keys = shared::fractional::keys_between(None, None, item_rows.len())?;
            for (row, key) in item_rows.iter().zip(keys) {
                let id: String = row.try_get("id")?;
                sqlx::query("UPDATE items SET position = ? WHERE id = ?")
                    .bind(key)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }

        tx.commit().await?;
        Ok(())
    }

    // Items CRUD
    pub async fn get_item(&self, id: Uuid) -> Result<Option<DbItem>> {
        let item = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, list_id, title, completed, position, notes, created_at, updated_at,
                   title_updated_at, completed_updated_at, notes_updated_at, position_updated_at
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
            INSERT INTO items (id, list_id, title, completed, position, notes, created_at, updated_at,
                               title_updated_at, completed_updated_at, notes_updated_at, position_updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(item.id.to_string())
        .bind(item.list_id.to_string())
        .bind(&item.title)
        .bind(item.completed as i64)
        .bind(&item.position)
        .bind(&item.notes)
        .bind(item.created_at)
        .bind(item.updated_at)
        .bind(item.field_times.title)
        .bind(item.field_times.completed)
        .bind(item.field_times.notes)
        .bind(item.field_times.position)
        .execute(&self.pool)
        .await?;

        Ok(())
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
        .bind(&list.position)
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

    pub async fn get_all_items(&self) -> Result<Vec<DbItem>> {
        let items = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, list_id, title, completed, position, notes, created_at, updated_at,
                   title_updated_at, completed_updated_at, notes_updated_at, position_updated_at
            FROM items
            ORDER BY position ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(items)
    }

    pub async fn get_items_for_list(&self, list_id: Uuid) -> Result<Vec<DbItem>> {
        let items = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, list_id, title, completed, position, notes, created_at, updated_at,
                   title_updated_at, completed_updated_at, notes_updated_at, position_updated_at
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
    /// Applies `mutation` and appends it to the log; returns its per-list sequence number, or `None`
    /// for an add of an item already deleted from the list, which leaves no trace.
    /// Updates only take effect when their `updated_at` is newer than the last write to the
    /// same item field, or to the list (last write wins, ties keep the row). This matches
    /// `Mutation::apply_to_items` / `apply_to_lists`, so a late-arriving stale update can never
    /// regress the state that snapshots are built from.
    pub async fn apply_mutation(
        &self,
        mutation: &Mutation,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let seq = self
            .apply_mutation_tx(&mut tx, mutation, timestamp, device_id, sequence_number)
            .await?;
        tx.commit().await?;
        Ok(seq)
    }

    /// Returns the `ListAdd`'s sequence number, or `None` if the list id was ever used or the token exists.
    pub async fn register_list(
        &self,
        list: &shared::List,
        token_hash: &str,
        timestamp: i64,
        device_id: Option<&str>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        // The token goes first: a write takes SQLite's lock, so the checks cannot race.
        let id = list.id.to_string();
        let inserted = sqlx::query(
            r#"
            INSERT OR IGNORE INTO share_tokens (token_hash, list_id, permission, created_at, created_by_device_id)
            SELECT ?, ?, 'write', ?, ?
            WHERE NOT EXISTS (SELECT 1 FROM lists WHERE id = ?)
              AND NOT EXISTS (SELECT 1 FROM deleted_lists WHERE list_id = ?)
              AND NOT EXISTS (SELECT 1 FROM share_tokens WHERE list_id = ?)
            "#,
        )
        .bind(token_hash)
        .bind(&id)
        .bind(timestamp)
        .bind(device_id)
        .bind(&id)
        .bind(&id)
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            return Ok(None);
        }
        let seq = self
            .apply_mutation_tx(&mut tx, &Mutation::ListAdd(list.clone()), timestamp, "api", 0)
            .await?;
        tx.commit().await?;
        Ok(seq)
    }

    async fn apply_mutation_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        mutation: &Mutation,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<Option<i64>> {
        if let Mutation::ItemAdd(item) = mutation {
            let deleted: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM deleted_items WHERE list_id = ? AND item_id = ?)")
                    .bind(item.list_id.to_string())
                    .bind(item.id.to_string())
                    .fetch_one(&mut **tx)
                    .await?;
            if deleted {
                return Ok(None);
            }
        }

        let seq = self
            .log_unified_mutation_tx(tx, mutation, timestamp, device_id, sequence_number)
            .await?;

        // `list_id` comes from the client, and is all that its token was checked against. List changes are
        // exempt: anyone could block a list by adding an item with its id elsewhere.
        let changes_a_list = matches!(
            mutation,
            Mutation::ListAdd(_)
                | Mutation::ListUpdateName { .. }
                | Mutation::ListUpdatePosition { .. }
                | Mutation::ListDelete(_)
        );
        let item_is_in_another_list: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM items WHERE id = ? AND list_id != ?)")
                .bind(mutation.target_id().to_string())
                .bind(mutation.list_id().to_string())
                .fetch_one(&mut **tx)
                .await?;
        if item_is_in_another_list && !changes_a_list {
            return Err(anyhow::anyhow!("The item is not in list {}", mutation.list_id()));
        }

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
                .bind(&list.position)
                .bind(list.is_default as i64)
                .execute(&mut **tx)
                .await?;
            }

            Mutation::ListUpdateName { id, name, updated_at } => {
                sqlx::query(
                    r#"
                    UPDATE lists
                    SET name = ?, updated_at = ?
                    WHERE id = ? AND updated_at < ?
                    "#,
                )
                .bind(name)
                .bind(updated_at)
                .bind(id.to_string())
                .bind(updated_at)
                .execute(&mut **tx)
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
                    WHERE id = ? AND updated_at < ?
                    "#,
                )
                .bind(position)
                .bind(updated_at)
                .bind(id.to_string())
                .bind(updated_at)
                .execute(&mut **tx)
                .await?;
            }

            Mutation::ListDelete(list_id) => {
                // Check if it's the default list
                let is_default: Option<(i64,)> =
                    sqlx::query_as("SELECT is_default FROM lists WHERE id = ? AND is_default = 1")
                        .bind(list_id.to_string())
                        .fetch_optional(&mut **tx)
                        .await?;

                if is_default.is_some() {
                    return Err(anyhow::anyhow!("Cannot delete default list"));
                }

                // Check if already deleted (idempotency via tombstone)
                let tombstone: Option<(i64,)> =
                    sqlx::query_as("SELECT deleted_at FROM deleted_lists WHERE list_id = ?")
                        .bind(list_id.to_string())
                        .fetch_optional(&mut **tx)
                        .await?;

                if tombstone.is_some() {
                    return Ok(Some(seq));
                }

                // Delete the list (CASCADE handles items via FK constraint)
                sqlx::query("DELETE FROM lists WHERE id = ?")
                    .bind(list_id.to_string())
                    .execute(&mut **tx)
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
                .execute(&mut **tx)
                .await?;

                tracing::info!("🗑️  Deleted list {} with CASCADE (tombstone created)", list_id);
            }

            Mutation::ItemAdd(item) => {
                // Check tombstone: reject items for deleted lists
                let is_deleted: Option<(i64,)> =
                    sqlx::query_as("SELECT deleted_at FROM deleted_lists WHERE list_id = ?")
                        .bind(item.list_id.to_string())
                        .fetch_optional(&mut **tx)
                        .await?;

                if is_deleted.is_some() {
                    return Err(anyhow::anyhow!("Cannot add item to deleted list {}", item.list_id));
                }

                // Verify list exists
                let list_exists: Option<(String,)> = sqlx::query_as("SELECT id FROM lists WHERE id = ?")
                    .bind(item.list_id.to_string())
                    .fetch_optional(&mut **tx)
                    .await?;

                if list_exists.is_none() {
                    return Err(anyhow::anyhow!("List {} does not exist", item.list_id));
                }

                // Insert item (idempotent: OR IGNORE on duplicate ID)
                sqlx::query(
                    r#"
                    INSERT OR IGNORE INTO items (id, list_id, title, completed, position, notes, created_at, updated_at,
                                                 title_updated_at, completed_updated_at, notes_updated_at,
                                                 position_updated_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    "#,
                )
                .bind(item.id.to_string())
                .bind(item.list_id.to_string())
                .bind(&item.title)
                .bind(item.completed as i64)
                .bind(&item.position)
                .bind(&item.notes)
                .bind(shared::current_timestamp_ms())
                .bind(item.updated_at)
                .bind(item.field_times.title)
                .bind(item.field_times.completed)
                .bind(item.field_times.notes)
                .bind(item.field_times.position)
                .execute(&mut **tx)
                .await?;
            }

            Mutation::ItemUpdateTitle {
                id,
                list_id,
                title,
                updated_at,
            } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET title = ?1, title_updated_at = ?2, updated_at = MAX(updated_at, ?2)
                    WHERE id = ?3 AND list_id = ?4 AND title_updated_at < ?2
                    "#,
                )
                .bind(title)
                .bind(updated_at)
                .bind(id.to_string())
                .bind(list_id.to_string())
                .execute(&mut **tx)
                .await?;
            }

            Mutation::ItemSetComplete {
                id,
                list_id,
                completed,
                updated_at,
            } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET completed = ?1, completed_updated_at = ?2, updated_at = MAX(updated_at, ?2)
                    WHERE id = ?3 AND list_id = ?4 AND completed_updated_at < ?2
                    "#,
                )
                .bind(*completed as i64)
                .bind(updated_at)
                .bind(id.to_string())
                .bind(list_id.to_string())
                .execute(&mut **tx)
                .await?;
            }

            Mutation::ItemUpdatePosition {
                id,
                list_id,
                position,
                updated_at,
            } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET position = ?1, position_updated_at = ?2, updated_at = MAX(updated_at, ?2)
                    WHERE id = ?3 AND list_id = ?4 AND position_updated_at < ?2
                    "#,
                )
                .bind(position)
                .bind(updated_at)
                .bind(id.to_string())
                .bind(list_id.to_string())
                .execute(&mut **tx)
                .await?;
            }

            Mutation::ItemUpdateNotes {
                id,
                list_id,
                notes,
                updated_at,
            } => {
                sqlx::query(
                    r#"
                    UPDATE items
                    SET notes = ?1, notes_updated_at = ?2, updated_at = MAX(updated_at, ?2)
                    WHERE id = ?3 AND list_id = ?4 AND notes_updated_at < ?2
                    "#,
                )
                .bind(notes)
                .bind(updated_at)
                .bind(id.to_string())
                .bind(list_id.to_string())
                .execute(&mut **tx)
                .await?;
            }

            Mutation::ItemDelete { id, list_id } => {
                sqlx::query("DELETE FROM items WHERE id = ? AND list_id = ?")
                    .bind(id.to_string())
                    .bind(list_id.to_string())
                    .execute(&mut **tx)
                    .await?;
                // Even if there was no such item: its add may still be on the way.
                sqlx::query(
                    "INSERT OR IGNORE INTO deleted_items (list_id, item_id) SELECT id, ? FROM lists WHERE id = ?",
                )
                .bind(id.to_string())
                .bind(list_id.to_string())
                .execute(&mut **tx)
                .await?;
            }
        }

        Ok(Some(seq))
    }

    /// Appends `mutation` to the log without applying it; returns its per-list sequence number.
    pub async fn log_unified_mutation(
        &self,
        mutation: &Mutation,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        let seq = self
            .log_unified_mutation_tx(&mut tx, mutation, timestamp, device_id, sequence_number)
            .await?;
        tx.commit().await?;
        Ok(seq)
    }

    async fn log_unified_mutation_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        mutation: &Mutation,
        timestamp: i64,
        device_id: &str,
        sequence_number: i64,
    ) -> Result<i64> {
        let list_id = mutation.list_id().to_string();
        let (last_seq,): (i64,) = sqlx::query_as(LIST_HEAD).bind(&list_id).fetch_one(&mut **tx).await?;
        let seq = last_seq + 1;
        sqlx::query(
            r#"
            INSERT INTO mutations (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number, list_seq)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(mutation.mutation_type())
        .bind(mutation.target_id().to_string())
        .bind(&list_id)
        .bind(serde_json::to_string(mutation)?)
        .bind(timestamp)
        .bind(device_id)
        .bind(sequence_number)
        .bind(seq)
        .execute(&mut **tx)
        .await?;

        Ok(seq)
    }

    /// The list's mutations with `list_seq > since`, oldest first, each with its `list_seq`.
    pub async fn mutations_after(&self, list_id: Uuid, since: i64) -> Result<Vec<(Mutation, i64)>> {
        let records = sqlx::query(
            r#"
            SELECT data, list_seq
            FROM mutations
            WHERE list_id = ? AND list_seq > ?
            ORDER BY list_seq ASC
            "#,
        )
        .bind(list_id.to_string())
        .bind(since)
        .fetch_all(&self.pool)
        .await?;

        records
            .iter()
            .map(|record| {
                let data: String = record.try_get("data")?;
                let seq: i64 = record.try_get("list_seq")?;
                Ok((serde_json::from_str(&data)?, seq))
            })
            .collect()
    }

    /// Every list's mutations with row `id > since`, oldest first, each with its row id.
    pub async fn mutations_after_any_list(&self, since: i64) -> Result<Vec<(Mutation, i64)>> {
        let records = sqlx::query(
            r#"
            SELECT data, id
            FROM mutations
            WHERE id > ?
            ORDER BY id ASC
            "#,
        )
        .bind(since)
        .fetch_all(&self.pool)
        .await?;

        records
            .iter()
            .map(|record| {
                let data: String = record.try_get("data")?;
                let id: i64 = record.try_get("id")?;
                Ok((serde_json::from_str(&data)?, id))
            })
            .collect()
    }

    /// The list's highest sequence number so far (0 if none).
    pub async fn list_cursor(&self, list_id: Uuid) -> Result<i64> {
        let (seq,): (i64,) = sqlx::query_as(LIST_HEAD)
            .bind(list_id.to_string())
            .fetch_one(&self.pool)
            .await?;
        Ok(seq)
    }

    /// The oldest `list_seq` a client may resume from without missing pruned history.
    pub async fn compaction_floor(&self, list_id: Uuid) -> Result<i64> {
        let row: Option<(i64,)> = sqlx::query_as("SELECT compaction_floor FROM lists WHERE id = ?")
            .bind(list_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(f,)| f).unwrap_or(0))
    }

    /// The list's current state and the cursor it is consistent with, or `None` if the list is gone.
    pub async fn snapshot(&self, list_id: Uuid) -> Result<Option<(Snapshot, i64)>> {
        let mut tx = self.pool.begin().await?;
        let list = sqlx::query_as::<_, crate::models::DbList>(
            r#"
            SELECT id, name, created_at, updated_at, position, is_default
            FROM lists
            WHERE id = ?
            "#,
        )
        .bind(list_id.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(list) = list else {
            return Ok(None);
        };
        let items = sqlx::query_as::<_, DbItem>(
            r#"
            SELECT id, list_id, title, completed, position, notes, created_at, updated_at,
                   title_updated_at, completed_updated_at, notes_updated_at, position_updated_at
            FROM items
            WHERE list_id = ?
            ORDER BY position ASC
            "#,
        )
        .bind(list_id.to_string())
        .fetch_all(&mut *tx)
        .await?;
        let (cursor,): (i64,) = sqlx::query_as(LIST_HEAD)
            .bind(list_id.to_string())
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;

        Ok(Some((
            Snapshot {
                list: list.to_list(),
                items: items.iter().map(DbItem::to_item).collect(),
            },
            cursor,
        )))
    }

    /// Shrinks the mutation log: updates beaten by another update of the same field, and operations on deleted targets older
    /// than `compact_after_ms` are dropped outright; everything older than `retention_ms`
    /// is dropped and the affected lists' `compaction_floor` raised so stale clients resync
    /// from a snapshot. `retention_ms == 0` disables retention pruning.
    pub async fn compact(&self, now_ms: i64, compact_after_ms: i64, retention_ms: i64) -> Result<CompactionStats> {
        let mut tx = self.pool.begin().await?;
        let compact_before = now_ms - compact_after_ms;

        let superseded = sqlx::query(
            r#"
            DELETE FROM mutations
            WHERE timestamp < ?
              AND mutation_type IN ('ItemUpdateTitle', 'ItemSetComplete', 'ItemUpdatePosition',
                                    'ItemUpdateNotes', 'ListUpdateName', 'ListUpdatePosition')
              AND list_seq < (SELECT MAX(list_seq) FROM mutations newest WHERE newest.list_id = mutations.list_id)
              AND EXISTS (
                  SELECT 1 FROM mutations winner
                  WHERE winner.target_id = mutations.target_id
                    AND winner.list_id = mutations.list_id
                    AND winner.mutation_type = mutations.mutation_type
                    AND (json_extract(winner.data, '$.' || winner.mutation_type || '.updated_at'), -winner.id)
                      > (json_extract(mutations.data, '$.' || mutations.mutation_type || '.updated_at'), -mutations.id)
              )
            "#,
        )
        .bind(compact_before)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        let deleted_targets = sqlx::query(
            r#"
            DELETE FROM mutations
            WHERE timestamp < ?
              AND mutation_type NOT IN ('ItemDelete', 'ListDelete')
              AND list_seq < (SELECT MAX(list_seq) FROM mutations newest WHERE newest.list_id = mutations.list_id)
              AND (
                  (target_id, list_id) IN (SELECT target_id, list_id FROM mutations WHERE mutation_type = 'ItemDelete')
                  OR list_id IN (SELECT target_id FROM mutations WHERE mutation_type = 'ListDelete')
              )
            "#,
        )
        .bind(compact_before)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        let mut expired = 0;
        if retention_ms > 0 {
            let retain_after = now_ms - retention_ms;
            let floors = sqlx::query(
                "SELECT list_id, MAX(list_seq) AS floor FROM mutations WHERE timestamp < ? GROUP BY list_id",
            )
            .bind(retain_after)
            .fetch_all(&mut *tx)
            .await?;
            for row in &floors {
                let list_id: String = row.try_get("list_id")?;
                let floor: i64 = row.try_get("floor")?;
                sqlx::query("UPDATE lists SET compaction_floor = MAX(compaction_floor, ?) WHERE id = ?")
                    .bind(floor)
                    .bind(list_id)
                    .execute(&mut *tx)
                    .await?;
            }
            expired = sqlx::query("DELETE FROM mutations WHERE timestamp < ?")
                .bind(retain_after)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }

        tx.commit().await?;
        Ok(CompactionStats {
            superseded,
            deleted_targets,
            expired,
        })
    }
}

/// Age after which a superseded update or an operation on a deleted target is compacted away.
pub const COMPACT_AFTER_MS: i64 = 10 * 60 * 1000;

/// Rows removed by one [`Database::compact`] pass, per rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompactionStats {
    pub superseded: u64,
    pub deleted_targets: u64,
    pub expired: u64,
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
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 100,
            field_times: shared::FieldTimes::all(100),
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
                position: "a0".to_string(),
                is_default: false,
            }),
            // Step 2: Add items AFTER list exists
            Mutation::ItemAdd(Item {
                id: item1_id,
                list_id,
                title: "Milk".to_string(),
                completed: false,
                position: "a0".to_string(),
                notes: String::new(),
                updated_at: 101,
                field_times: shared::FieldTimes::all(101),
            }),
            Mutation::ItemAdd(Item {
                id: item2_id,
                list_id,
                title: "Eggs".to_string(),
                completed: false,
                position: "a1".to_string(),
                notes: String::new(),
                updated_at: 102,
                field_times: shared::FieldTimes::all(102),
            }),
            // Step 3: Update items
            Mutation::ItemSetComplete {
                id: item1_id,
                list_id,
                completed: true,
                updated_at: 103,
            },
            Mutation::ItemUpdateTitle {
                id: item2_id,
                list_id,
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
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 100,
            field_times: shared::FieldTimes::all(100),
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
            position: "a0".to_string(),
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
            position: "a0".to_string(),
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
                position: "a0".to_string(),
                is_default: false,
            }),
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Milk".to_string(),
                completed: false,
                position: "a0".to_string(),
                notes: String::new(),
                updated_at: 100,
                field_times: shared::FieldTimes::all(100),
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
        .bind("a0")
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
        .bind("a0")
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
        .bind("a0")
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
