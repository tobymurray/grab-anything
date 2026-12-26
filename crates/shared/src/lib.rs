pub mod fractional;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Permission level for capability tokens
/// This is capability-based security: possession of a token grants the specified permission
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Permission {
    /// Read-only access: can fetch list metadata, items, and sync down mutations
    Read,
    /// Write access: can read AND write (includes all read permissions)
    Write,
}

impl Permission {
    /// Check if this permission grants write access
    pub fn can_write(&self) -> bool {
        matches!(self, Permission::Write)
    }

    /// Check if this permission grants read access
    pub fn can_read(&self) -> bool {
        // Both Read and Write grant read access
        true
    }

    /// Convert permission to string (for database storage)
    pub fn as_str(&self) -> &'static str {
        match self {
            Permission::Read => "read",
            Permission::Write => "write",
        }
    }
}

impl std::str::FromStr for Permission {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "read" => Ok(Permission::Read),
            "write" => Ok(Permission::Write),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: Uuid,
    pub list_id: Uuid, // Required, non-null
    pub title: String,
    pub completed: bool,
    pub position: String,
    /// Timestamp of last update in milliseconds since Unix epoch
    /// Used for Last-Write-Wins conflict resolution
    pub updated_at: i64,
}

impl Item {
    pub fn new(list_id: Uuid, title: impl Into<String>, position: impl Into<String>) -> Self {
        Self::new_with_timestamp(list_id, title, position, current_timestamp_ms())
    }

    pub fn new_with_timestamp(
        list_id: Uuid,
        title: impl Into<String>,
        position: impl Into<String>,
        updated_at: i64,
    ) -> Self {
        Self {
            id: Uuid::now_v7(),
            list_id,
            title: title.into(),
            completed: false,
            position: position.into(),
            updated_at,
        }
    }
}

/// List represents a collection of items
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct List {
    pub id: Uuid,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub position: String,
    pub is_default: bool,
}

impl List {
    pub fn new(name: impl Into<String>, position: impl Into<String>, is_default: bool) -> Self {
        let now = current_timestamp_ms();
        Self {
            id: Uuid::now_v7(),
            name: name.into(),
            created_at: now,
            updated_at: now,
            position: position.into(),
            is_default,
        }
    }
}

/// Get current timestamp in milliseconds since Unix epoch
/// This is portable across WASM and native Rust
#[cfg(target_arch = "wasm32")]
pub fn current_timestamp_ms() -> i64 {
    js_sys::Date::now() as i64
}

#[cfg(not(target_arch = "wasm32"))]
pub fn current_timestamp_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// The `updated_at` to stamp on a new update of an entity last updated at `seen`: the
/// current wall clock, or one millisecond past `seen` if the clock is behind it. This
/// keeps a device whose clock lags behind from losing every conflict, since both the
/// client and the server only apply an update whose `updated_at` is strictly newer.
pub fn next_updated_at(seen: i64) -> i64 {
    current_timestamp_ms().max(seen.saturating_add(1))
}

/// Unified mutation enum for both lists and items
/// All mutations are idempotent - applying multiple times has the same effect as applying once
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Mutation {
    // List mutations
    ListAdd(List),
    ListUpdateName {
        id: Uuid,
        name: String,
        updated_at: i64,
    },
    ListUpdatePosition {
        id: Uuid,
        position: String,
        updated_at: i64,
    },
    ListDelete(Uuid),

    // Item mutations.  All carry `list_id` so the server can route broadcasts
    // and gate auth without a database lookup, and so the audit log row always
    // has a non-NULL list_id even after the row is deleted.
    ItemAdd(Item),
    ItemUpdateTitle {
        id: Uuid,
        list_id: Uuid,
        title: String,
        updated_at: i64,
    },
    ItemSetComplete {
        id: Uuid,
        list_id: Uuid,
        completed: bool,
        updated_at: i64,
    },
    ItemUpdatePosition {
        id: Uuid,
        list_id: Uuid,
        position: String,
        updated_at: i64,
    },
    ItemDelete {
        id: Uuid,
        list_id: Uuid,
    },
}

impl Mutation {
    /// Apply mutation to in-memory list state (idempotent)
    pub fn apply_to_lists(&self, lists: &mut Vec<List>) {
        match self {
            Mutation::ListAdd(list) if !lists.iter().any(|l| l.id == list.id) => {
                // Idempotent: only add if absent.
                lists.push(list.clone());
                lists.sort_by(|a, b| a.position.cmp(&b.position));
            }
            Mutation::ListUpdateName { id, name, updated_at } => {
                if let Some(list) = lists.iter_mut().find(|l| l.id == *id) {
                    list.name = name.clone();
                    list.updated_at = *updated_at;
                }
            }
            Mutation::ListUpdatePosition {
                id,
                position,
                updated_at,
            } => {
                if let Some(list) = lists.iter_mut().find(|l| l.id == *id) {
                    list.position = position.clone();
                    list.updated_at = *updated_at;
                    // Re-sort by position
                    lists.sort_by(|a, b| a.position.cmp(&b.position));
                }
            }
            Mutation::ListDelete(id) => {
                lists.retain(|l| l.id != *id);
            }
            _ => {} // Item mutations don't affect lists
        }
    }

    /// Apply mutation to in-memory item state (idempotent)
    pub fn apply_to_items(&self, items: &mut Vec<Item>) {
        match self {
            Mutation::ItemAdd(item) if !items.iter().any(|i| i.id == item.id) => {
                // Idempotent: only add if absent.
                items.push(item.clone());
                items.sort_by(|a, b| a.position.cmp(&b.position));
            }
            Mutation::ItemUpdateTitle {
                id, title, updated_at, ..
            } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.title = title.clone();
                    item.updated_at = *updated_at;
                }
            }
            Mutation::ItemSetComplete {
                id,
                completed,
                updated_at,
                ..
            } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.completed = *completed;
                    item.updated_at = *updated_at;
                }
            }
            Mutation::ItemUpdatePosition {
                id,
                position,
                updated_at,
                ..
            } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id) {
                    item.position = position.clone();
                    item.updated_at = *updated_at;
                    // Re-sort by position
                    items.sort_by(|a, b| a.position.cmp(&b.position));
                }
            }
            Mutation::ItemDelete { id, .. } => {
                items.retain(|i| i.id != *id);
            }
            _ => {} // List mutations don't affect items
        }
    }

    /// Get the target ID of this mutation (either list or item)
    pub fn target_id(&self) -> Uuid {
        match self {
            Mutation::ListAdd(list) => list.id,
            Mutation::ListUpdateName { id, .. } => *id,
            Mutation::ListUpdatePosition { id, .. } => *id,
            Mutation::ListDelete(id) => *id,
            Mutation::ItemAdd(item) => item.id,
            Mutation::ItemUpdateTitle { id, .. } => *id,
            Mutation::ItemSetComplete { id, .. } => *id,
            Mutation::ItemUpdatePosition { id, .. } => *id,
            Mutation::ItemDelete { id, .. } => *id,
        }
    }

    /// Get the list_id this mutation targets.  Every variant carries it, so
    /// callers never need to consult the database to route a mutation.
    pub fn list_id(&self) -> Uuid {
        match self {
            Mutation::ListAdd(list) => list.id,
            Mutation::ListUpdateName { id, .. } => *id,
            Mutation::ListUpdatePosition { id, .. } => *id,
            Mutation::ListDelete(id) => *id,
            Mutation::ItemAdd(item) => item.list_id,
            Mutation::ItemUpdateTitle { list_id, .. } => *list_id,
            Mutation::ItemSetComplete { list_id, .. } => *list_id,
            Mutation::ItemUpdatePosition { list_id, .. } => *list_id,
            Mutation::ItemDelete { list_id, .. } => *list_id,
        }
    }

    /// Get the mutation type as a string for logging
    pub fn mutation_type(&self) -> &'static str {
        match self {
            Mutation::ListAdd(_) => "ListAdd",
            Mutation::ListUpdateName { .. } => "ListUpdateName",
            Mutation::ListUpdatePosition { .. } => "ListUpdatePosition",
            Mutation::ListDelete(_) => "ListDelete",
            Mutation::ItemAdd(_) => "ItemAdd",
            Mutation::ItemUpdateTitle { .. } => "ItemUpdateTitle",
            Mutation::ItemSetComplete { .. } => "ItemSetComplete",
            Mutation::ItemUpdatePosition { .. } => "ItemUpdatePosition",
            Mutation::ItemDelete { .. } => "ItemDelete",
        }
    }

    /// Sort mutations by dependency to ensure correct application order.
    /// This prevents foreign key errors when syncing list+item operations together.
    ///
    /// Order:
    /// 1. List additions (must come first - creates the list)
    /// 2. List updates (after list exists)
    /// 3. Item additions (after list exists)
    /// 4. Item updates (after items exist)
    /// 5. Deletions (last - cleanup operations)
    pub fn sort_by_dependency(mutations: &mut [Mutation]) {
        mutations.sort_by_key(|m| match m {
            // Priority 0: List additions (must come first - creates the list)
            Mutation::ListAdd(_) => (0, 0),

            // Priority 1: List updates (after list exists)
            Mutation::ListUpdateName { .. } => (1, 0),
            Mutation::ListUpdatePosition { .. } => (1, 1),

            // Priority 2: Item additions (after list exists)
            Mutation::ItemAdd(_) => (2, 0),

            // Priority 3: Item updates (after items exist)
            Mutation::ItemUpdateTitle { .. } => (3, 0),
            Mutation::ItemSetComplete { .. } => (3, 1),
            Mutation::ItemUpdatePosition { .. } => (3, 2),

            // Priority 4: Deletions (last - cleanup operations)
            Mutation::ItemDelete { .. } => (4, 0),
            Mutation::ListDelete(_) => (4, 1), // List deletes last (CASCADE will handle items)
        });
    }

    /// Compare two mutations for equality based on target ID.
    /// Used for deduplication - two mutations targeting the same entity
    /// are considered equal regardless of their payload values.
    ///
    /// Example: Two `ItemUpdateTitle` mutations for the same item ID
    /// are equal even if they have different title values (last write wins).
    pub fn equals_for_dedup(&self, other: &Mutation) -> bool {
        use Mutation::*;
        match (self, other) {
            // List mutations
            (ListAdd(list_a), ListAdd(list_b)) => list_a.id == list_b.id,
            (ListUpdateName { id: id_a, .. }, ListUpdateName { id: id_b, .. }) => id_a == id_b,
            (ListUpdatePosition { id: id_a, .. }, ListUpdatePosition { id: id_b, .. }) => id_a == id_b,
            (ListDelete(id_a), ListDelete(id_b)) => id_a == id_b,

            // Item mutations
            (ItemAdd(item_a), ItemAdd(item_b)) => item_a.id == item_b.id,
            (ItemUpdateTitle { id: id_a, .. }, ItemUpdateTitle { id: id_b, .. }) => id_a == id_b,
            (ItemSetComplete { id: id_a, .. }, ItemSetComplete { id: id_b, .. }) => id_a == id_b,
            (ItemUpdatePosition { id: id_a, .. }, ItemUpdatePosition { id: id_b, .. }) => id_a == id_b,
            (ItemDelete { id: id_a, .. }, ItemDelete { id: id_b, .. }) => id_a == id_b,

            // Different types are not equal
            _ => false,
        }
    }
}

/// Deduplicate a batch of item mutations received from the server.
///
/// For each `(mutation_type, item_id)` pair, only the last mutation in the
/// input is kept, so duplicate position-updates or title-updates for the same
/// item do not fire twice.  `ItemAdd` mutations for items already present in
/// `existing_item_ids` are discarded.
///
/// Returns the surviving mutations in an unspecified order; callers that need a
/// stable order should sort the result themselves.
pub fn dedup_item_mutations(mutations: Vec<Mutation>, existing_item_ids: &[Uuid]) -> Vec<Mutation> {
    // Key: (mutation_type_str, item_id) — uniquely identifies one field of one item.
    // This ensures that an `ItemUpdateTitle` and an `ItemSetComplete` for the same
    // item are treated as distinct entries (different fields), while two
    // `ItemUpdateTitle` mutations for the same item correctly collapse to one
    // (last-write-wins within the batch).
    let mut latest: std::collections::HashMap<(&'static str, Uuid), Mutation> = std::collections::HashMap::new();

    for mutation in mutations {
        match &mutation {
            Mutation::ItemAdd(item) => {
                if !existing_item_ids.contains(&item.id) {
                    latest.insert((mutation.mutation_type(), item.id), mutation);
                }
            }
            _ => {
                latest.insert((mutation.mutation_type(), mutation.target_id()), mutation);
            }
        }
    }

    latest.into_values().collect()
}

/// Returns `true` if a server-originating item mutation should be applied
/// given the local item's current `updated_at`.
///
/// Pass `None` when the item does not exist locally — the mutation will no-op
/// anyway, so `true` is safe.
///
/// Only the three update variants are gated. `ItemAdd` and `ItemDelete` always
/// return `true`; they have their own idempotency guards elsewhere.
///
/// Ties (equal timestamps) return `false` so that local state is preserved,
/// consistent with [`merge_items_lww`].
pub fn item_mutation_wins_lww(mutation: &Mutation, local_updated_at: Option<i64>) -> bool {
    let Some(local_ts) = local_updated_at else {
        return true;
    };
    match mutation {
        Mutation::ItemUpdateTitle { updated_at, .. }
        | Mutation::ItemSetComplete { updated_at, .. }
        | Mutation::ItemUpdatePosition { updated_at, .. } => *updated_at > local_ts,
        _ => true,
    }
}

/// Returns `true` if a server-originating list mutation should be applied
/// given the local list's current `updated_at`.
///
/// Same rules as [`item_mutation_wins_lww`] but for lists.
pub fn list_mutation_wins_lww(mutation: &Mutation, local_updated_at: Option<i64>) -> bool {
    let Some(local_ts) = local_updated_at else {
        return true;
    };
    match mutation {
        Mutation::ListUpdateName { updated_at, .. } | Mutation::ListUpdatePosition { updated_at, .. } => {
            *updated_at > local_ts
        }
        _ => true,
    }
}

/// Merge local and server items using Last-Write-Wins (LWW) semantics.
///
/// - Items present **only on the server**: added to the result.
/// - Items present **only locally** (e.g. created offline): kept in the result.
/// - Items present on **both sides**: the version with the later `updated_at`
///   wins. Equal timestamps keep the local version (no-op preference).
///
/// The result is sorted ascending by `position`.
pub fn merge_items_lww(mut local: Vec<Item>, server: Vec<Item>) -> Vec<Item> {
    for server_item in server {
        if let Some(local_item) = local.iter_mut().find(|i| i.id == server_item.id) {
            if server_item.updated_at > local_item.updated_at {
                *local_item = server_item;
            }
            // else: local is newer or equal — keep it unchanged
        } else {
            local.push(server_item);
        }
    }
    local.sort_by(|a, b| a.position.cmp(&b.position));
    local
}

/// Merge local and server lists using Last-Write-Wins (LWW) semantics.
///
/// Same rules as [`merge_items_lww`] but for lists.
pub fn merge_lists_lww(mut local: Vec<List>, server: Vec<List>) -> Vec<List> {
    for server_list in server {
        if let Some(local_list) = local.iter_mut().find(|l| l.id == server_list.id) {
            if server_list.updated_at > local_list.updated_at {
                *local_list = server_list;
            }
            // else: local is newer or equal — keep it unchanged
        } else {
            local.push(server_list);
        }
    }
    local.sort_by(|a, b| a.position.cmp(&b.position));
    local
}

/// Return the position a newly added item should receive so it sorts last
/// within `list_id`.
///
/// Items from other lists are ignored; only items belonging to `list_id`
/// contribute to the maximum.  Returns `1.0` when the list is empty.
pub fn next_item_position(items: &[Item], list_id: Uuid) -> String {
    let last = items
        .iter()
        .filter(|i| i.list_id == list_id)
        .map(|i| i.position.as_str())
        .max();
    fractional::key_between(last, None).unwrap_or_else(|_| fractional::first_key())
}

/// Calculate the new position for a drag-reordered item.
///
/// `list_items` must contain **only** the items visible in the drag list —
/// filtered to the same list ID and the same display mode (Active / Completed /
/// All), sorted by ascending `position`. This must exactly match the slice of
/// elements SortableJS is managing; otherwise DOM indices will reference the
/// wrong items.
///
/// `old_idx` and `new_idx` are the 0-based DOM indices reported by SortableJS
/// in its `onEnd` event.
///
/// Returns `Some((item_id, new_position))`, or `None` if the move is a no-op
/// (`old_idx == new_idx`) or `old_idx` is out of bounds.
pub fn calculate_reorder_position(list_items: &[Item], old_idx: usize, new_idx: usize) -> Option<(Uuid, String)> {
    if old_idx == new_idx {
        return None;
    }
    let moved_item = list_items.get(old_idx)?;
    let remaining: Vec<&Item> = list_items
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != old_idx)
        .map(|(_, item)| item)
        .collect();
    let before = new_idx
        .checked_sub(1)
        .and_then(|i| remaining.get(i))
        .map(|i| i.position.as_str());
    let after = remaining.get(new_idx).map(|i| i.position.as_str());
    let position = fractional::key_between(before, after).ok()?;
    Some((moved_item.id, position))
}

/// Wire protocol message for WebSocket communication between frontend and backend.
///
/// Both sides must agree on the serialisation format.  Having a single definition
/// here guarantees that: any change to the protocol is a single-file edit that
/// produces compile errors on every call site in both crates.
///
/// ## Auth handshake (Phase 6.3)
///
/// On connect the server waits up to 5 s for a client `Auth` message:
/// 1. Client → Server: `Auth { tokens: [token1, token2, ...] }`
/// 2. Server verifies each token, builds the authorized list-id set.
/// 3. Server → Client: `AuthAck { subscribed_lists: [list_id1, ...] }`
/// 4. Server only forwards mutations whose `list_id` is in the authorized set.
/// 5. Server rejects incoming mutations whose `list_id` is not in the set.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WsMessage {
    /// Client → server: apply this mutation.
    Mutate {
        mutation: Mutation,
        device_id: String,
    },
    /// Server → clients: `mutation` was applied as sequence number `seq` of its list.
    Mutated {
        mutation: Mutation,
        seq: i64,
        device_id: String,
    },
    /// Server broadcast channel overflowed; the client missed `missed` mutations.
    /// Client must perform a full HTTP sync to recover.
    ResyncRequired {
        missed: u64,
    },
    Ping,
    Pong,
    /// Sent by the client immediately after connecting to identify which lists it
    /// is authorised to access.  `tokens` are raw (un-hashed) capability tokens.
    Auth {
        tokens: Vec<String>,
        /// The client's [`PROTOCOL_VERSION`]; absent from clients that predate it.
        #[serde(default)]
        protocol: u32,
    },
    /// Server acknowledgement of a successful `Auth` message.
    /// `subscribed_lists` is the subset of lists the server will stream mutations for.
    AuthAck {
        subscribed_lists: Vec<Uuid>,
        /// The server's [`PROTOCOL_VERSION`].
        protocol: u32,
    },
}

/// The wire-protocol version this build speaks. Bump it on any change to the sync or
/// WebSocket message shapes; clients that see a newer server version reload themselves.
pub const PROTOCOL_VERSION: u32 = 2;

/// How a client at `client` relates to a server at `server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolCheck {
    Compatible,
    /// The server speaks a newer protocol; the client must update.
    ClientOutdated,
    /// The client speaks a newer protocol than the server; wait for the server to update.
    ServerOutdated,
}

pub fn check_protocol(client: u32, server: u32) -> ProtocolCheck {
    match client.cmp(&server) {
        std::cmp::Ordering::Equal => ProtocolCheck::Compatible,
        std::cmp::Ordering::Less => ProtocolCheck::ClientOutdated,
        std::cmp::Ordering::Greater => ProtocolCheck::ServerOutdated,
    }
}

/// `list_id` was `id` before `token` existed. A server that old must refuse this request: it would
/// ignore `token` and create a list nobody can open.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateListRequest {
    pub list_id: Uuid,
    pub name: String,
    pub position: String,
    pub is_default: bool,
    /// The list's first write token, as [`validate_new_token`] allows.
    pub token: String,
    pub device_id: Option<String>,
}

/// `POST /api/sync` body: pending mutations plus the list's last seen cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRequest {
    pub mutations: Vec<Mutation>,
    /// The `cursor` from the previous response; `None` asks for a snapshot.
    pub since: Option<i64>,
    pub device_id: Option<String>,
    /// The client's [`PROTOCOL_VERSION`]; absent from clients that predate it.
    #[serde(default)]
    pub protocol: u32,
}

/// The current state of one list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    pub list: List,
    pub items: Vec<Item>,
}

/// `POST /api/sync` response: either the mutations after `since`, or a snapshot when
/// the client had no cursor or one older than the retained history (`reset`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncResponse {
    pub mutations: Vec<Mutation>,
    /// Pass back as `since` next time.
    pub cursor: i64,
    pub snapshot: Option<Snapshot>,
    pub reset: bool,
    /// The server's [`PROTOCOL_VERSION`].
    pub protocol: u32,
}

/// Maximum length of a user-supplied text field, in chars.
pub const MAX_TEXT_LEN: usize = 1_000;

pub fn validate_text(field: &str, value: &str) -> Result<(), String> {
    let len = value.chars().count();
    if len > MAX_TEXT_LEN {
        return Err(format!("{field} is too long ({len} chars, max {MAX_TEXT_LEN})"));
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(format!("{field} contains control characters"));
    }
    Ok(())
}

/// 128 bits in base64url without padding.
pub const MIN_TOKEN_LEN: usize = 22;
pub const MAX_TOKEN_LEN: usize = 64;

/// Checks the shape only; it cannot tell whether the token is random.
pub fn validate_new_token(token: &str) -> Result<(), String> {
    if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&token.len()) {
        return Err(format!("token must be {MIN_TOKEN_LEN} to {MAX_TOKEN_LEN} characters"));
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("token must be base64url or hex".to_string());
    }
    Ok(())
}

pub fn validate_position(field: &str, value: &str) -> Result<(), String> {
    if fractional::is_valid_key(value) {
        Ok(())
    } else {
        Err(format!("{field} is not a valid order key: {value:?}"))
    }
}

impl Mutation {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Mutation::ListAdd(list) => {
                validate_text("list name", &list.name)?;
                validate_position("list position", &list.position)
            }
            Mutation::ListUpdateName { name, .. } => validate_text("list name", name),
            Mutation::ListUpdatePosition { position, .. } => validate_position("list position", position),
            Mutation::ListDelete(_) => Ok(()),
            Mutation::ItemAdd(item) => {
                validate_text("item title", &item.title)?;
                validate_position("item position", &item.position)
            }
            Mutation::ItemUpdateTitle { title, .. } => validate_text("item title", title),
            Mutation::ItemSetComplete { .. } => Ok(()),
            Mutation::ItemUpdatePosition { position, .. } => validate_position("item position", position),
            Mutation::ItemDelete { .. } => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    /// An order key whose rank matches `n` (tenths), so numeric test fixtures keep their order.
    fn key(n: f64) -> String {
        static KEYS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        KEYS.get_or_init(|| fractional::keys_between(None, None, 2_000).unwrap())[(n * 10.0).round() as usize].clone()
    }
    use super::*;

    #[test]
    fn test_sort_mutations_by_dependency() {
        let list_id = Uuid::now_v7();
        let item1_id = Uuid::now_v7();
        let item2_id = Uuid::now_v7();

        // Create mutations in random order (worst case: items before lists)
        let mut mutations = vec![
            // Items first (should be moved after list)
            Mutation::ItemAdd(Item {
                id: item1_id,
                list_id,
                title: "Item 1".to_string(),
                completed: false,
                position: key(1.0),
                updated_at: 100,
            }),
            Mutation::ItemSetComplete {
                id: item1_id,
                list_id,
                completed: true,
                updated_at: 100,
            },
            // List deletion (should be last)
            Mutation::ListDelete(list_id),
            // Item updates (should be middle)
            Mutation::ItemUpdateTitle {
                id: item2_id,
                list_id,
                title: "Updated".to_string(),
                updated_at: 100,
            },
            // List creation (should be first!)
            Mutation::ListAdd(List {
                id: list_id,
                name: "Test List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: key(1.0),
                is_default: false,
            }),
            // More item operations
            Mutation::ItemAdd(Item {
                id: item2_id,
                list_id,
                title: "Item 2".to_string(),
                completed: false,
                position: key(2.0),
                updated_at: 100,
            }),
            // List updates (should be after list add, before items)
            Mutation::ListUpdateName {
                id: list_id,
                name: "Updated List".to_string(),
                updated_at: 100,
            },
            Mutation::ListUpdatePosition {
                id: list_id,
                position: key(5.0),
                updated_at: 100,
            },
            // Item deletion (should be before list deletion)
            Mutation::ItemDelete { id: item1_id, list_id },
        ];

        // Sort the mutations
        Mutation::sort_by_dependency(&mut mutations);

        // Verify correct order
        let types: Vec<_> = mutations.iter().map(|m| m.mutation_type()).collect();

        // Expected order:
        // 1. ListAdd (priority 0)
        // 2. ListUpdateName (priority 1.0)
        // 3. ListUpdatePosition (priority 1.1)
        // 4. ItemAdd x2 (priority 2)
        // 5. ItemUpdateTitle (priority 3.0)
        // 6. ItemSetComplete (priority 3.1)
        // 7. ItemDelete (priority 4.0)
        // 8. ListDelete (priority 4.1)

        assert_eq!(types[0], "ListAdd", "ListAdd should be first");
        assert_eq!(types[1], "ListUpdateName", "ListUpdateName should be second");
        assert_eq!(types[2], "ListUpdatePosition", "ListUpdatePosition should be third");

        // ItemAdd mutations (order among same priority is preserved)
        assert!(
            types[3] == "ItemAdd" && types[4] == "ItemAdd",
            "ItemAdd mutations should come after list operations"
        );

        assert_eq!(types[5], "ItemUpdateTitle", "ItemUpdateTitle should come after ItemAdd");
        assert_eq!(types[6], "ItemSetComplete", "ItemSetComplete should come after updates");
        assert_eq!(types[7], "ItemDelete", "ItemDelete should come before ListDelete");
        assert_eq!(types[8], "ListDelete", "ListDelete should be last");
    }

    #[test]
    fn test_sort_mutations_minimal_case() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();

        // Simplest case: item before list (classic foreign key error scenario)
        let mut mutations = vec![
            Mutation::ItemAdd(Item {
                id: item_id,
                list_id,
                title: "Item".to_string(),
                completed: false,
                position: key(1.0),
                updated_at: 100,
            }),
            Mutation::ListAdd(List {
                id: list_id,
                name: "List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: key(1.0),
                is_default: false,
            }),
        ];

        Mutation::sort_by_dependency(&mut mutations);

        assert_eq!(
            mutations[0].mutation_type(),
            "ListAdd",
            "List must come before items that reference it"
        );
        assert_eq!(mutations[1].mutation_type(), "ItemAdd", "Item must come after its list");
    }

    #[test]
    fn test_sort_mutations_empty() {
        let mut mutations: Vec<Mutation> = vec![];
        Mutation::sort_by_dependency(&mut mutations);
        assert_eq!(mutations.len(), 0, "Empty mutations should remain empty");
    }

    #[test]
    fn test_sort_mutations_single() {
        let mut mutations = vec![Mutation::ListAdd(List {
            id: Uuid::now_v7(),
            name: "List".to_string(),
            created_at: 100,
            updated_at: 100,
            position: key(1.0),
            is_default: false,
        })];

        Mutation::sort_by_dependency(&mut mutations);
        assert_eq!(mutations.len(), 1, "Single mutation should remain");
    }

    #[test]
    fn test_sort_mutations_preserves_stability() {
        let list_id = Uuid::now_v7();
        let item1_id = Uuid::now_v7();
        let item2_id = Uuid::now_v7();
        let item3_id = Uuid::now_v7();

        // Multiple items with same priority - order should be preserved
        let mut mutations = vec![
            Mutation::ListAdd(List {
                id: list_id,
                name: "List".to_string(),
                created_at: 100,
                updated_at: 100,
                position: key(1.0),
                is_default: false,
            }),
            Mutation::ItemAdd(Item {
                id: item1_id,
                list_id,
                title: "Item 1".to_string(),
                completed: false,
                position: key(1.0),
                updated_at: 100,
            }),
            Mutation::ItemAdd(Item {
                id: item2_id,
                list_id,
                title: "Item 2".to_string(),
                completed: false,
                position: key(2.0),
                updated_at: 100,
            }),
            Mutation::ItemAdd(Item {
                id: item3_id,
                list_id,
                title: "Item 3".to_string(),
                completed: false,
                position: key(3.0),
                updated_at: 100,
            }),
        ];

        Mutation::sort_by_dependency(&mut mutations);

        // Verify list is first
        assert_eq!(mutations[0].mutation_type(), "ListAdd");

        // Verify items maintain their original order (stable sort)
        match (&mutations[1], &mutations[2], &mutations[3]) {
            (Mutation::ItemAdd(i1), Mutation::ItemAdd(i2), Mutation::ItemAdd(i3)) => {
                assert_eq!(i1.id, item1_id);
                assert_eq!(i2.id, item2_id);
                assert_eq!(i3.id, item3_id);
            }
            _ => panic!("Expected three ItemAdd mutations in order"),
        }
    }

    #[test]
    fn test_mutations_equal_same_item_add() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutation1 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(),
            completed: false,
            position: key(1.0),
            updated_at: 100,
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(), // Same item, even with same data
            completed: false,
            position: key(1.0),
            updated_at: 100,
        });

        assert!(
            mutation1.equals_for_dedup(&mutation2),
            "Two ItemAdd mutations with same ID should be equal"
        );
    }

    #[test]
    fn test_mutations_equal_different_item_ids() {
        let item1_id = Uuid::now_v7();
        let item2_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutation1 = Mutation::ItemAdd(Item {
            id: item1_id,
            list_id,
            title: "Item 1".to_string(),
            completed: false,
            position: key(1.0),
            updated_at: 100,
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item2_id,
            list_id,
            title: "Item 2".to_string(),
            completed: false,
            position: key(2.0),
            updated_at: 100,
        });

        assert!(
            !mutation1.equals_for_dedup(&mutation2),
            "ItemAdd mutations with different IDs should not be equal"
        );
    }

    #[test]
    fn test_mutations_equal_same_update_title() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutation1 = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "Title 1".to_string(),
            updated_at: 100,
        };

        let mutation2 = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "Title 2".to_string(), // Different title, but same target ID
            updated_at: 200,
        };

        assert!(
            mutation1.equals_for_dedup(&mutation2),
            "Two UpdateTitle mutations for same item should be equal (dedup logic)"
        );
    }

    #[test]
    fn test_mutations_equal_different_mutation_types() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutation1 = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "Title".to_string(),
            updated_at: 100,
        };

        let mutation2 = Mutation::ItemSetComplete {
            id: item_id,
            list_id,
            completed: true,
            updated_at: 100,
        };

        assert!(
            !mutation1.equals_for_dedup(&mutation2),
            "Different mutation types should not be equal"
        );
    }

    #[test]
    fn test_mutations_equal_list_mutations() {
        let list_id = Uuid::now_v7();

        let mutation1 = Mutation::ListUpdateName {
            id: list_id,
            name: "Name 1".to_string(),
            updated_at: 100,
        };

        let mutation2 = Mutation::ListUpdateName {
            id: list_id,
            name: "Name 2".to_string(),
            updated_at: 200,
        };

        assert!(
            mutation1.equals_for_dedup(&mutation2),
            "ListUpdateName mutations for same list should be equal"
        );
    }

    #[test]
    fn test_mutations_equal_delete_mutations() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutation1 = Mutation::ItemDelete { id: item_id, list_id };
        let mutation2 = Mutation::ItemDelete { id: item_id, list_id };

        assert!(
            mutation1.equals_for_dedup(&mutation2),
            "Delete mutations for same item should be equal"
        );
    }

    // ── dedup_item_mutations ──────────────────────────────────────────────────

    /// Builds a minimal Item for use in dedup tests.
    fn make_item_for_dedup(id: Uuid, list_id: Uuid) -> Item {
        Item {
            id,
            list_id,
            title: "item".to_string(),
            completed: false,
            position: key(1.0),
            updated_at: 0,
        }
    }

    /// When the server sends `ItemUpdateTitle` for one item and `ItemSetComplete`
    /// for a *different* item in the same batch, both mutations must survive.
    ///
    /// This is the canonical reproduction of the bug: with the old HashMap key
    /// scheme (`None` for everything that isn't `ItemAdd` or `ItemUpdatePosition`),
    /// the second mutation silently overwrites the first because they share the
    /// same `None` key.
    #[test]
    fn test_dedup_two_different_items_different_types_both_survive() {
        let item_a = Uuid::now_v7();
        let item_b = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutations = vec![
            Mutation::ItemUpdateTitle {
                id: item_a,
                list_id,
                title: "Updated A".to_string(),
                updated_at: 100,
            },
            Mutation::ItemSetComplete {
                id: item_b,
                list_id,
                completed: true,
                updated_at: 100,
            },
        ];

        let result = dedup_item_mutations(mutations, &[]);

        // BUG: old code returns len=1 because both map to None key.
        assert_eq!(
            result.len(),
            2,
            "ItemUpdateTitle for item A and ItemSetComplete for item B must both survive \
             deduplication — they target different items"
        );
    }

    /// A batch with ItemUpdateTitle + ItemSetComplete + ItemDelete, each for a
    /// *different* item, should produce three survivors.  The old `None`-key code
    /// would collapse all three to one.
    #[test]
    fn test_dedup_three_different_items_different_types_all_survive() {
        let item_a = Uuid::now_v7();
        let item_b = Uuid::now_v7();
        let item_c = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutations = vec![
            Mutation::ItemUpdateTitle {
                id: item_a,
                list_id,
                title: "A title".to_string(),
                updated_at: 100,
            },
            Mutation::ItemSetComplete {
                id: item_b,
                list_id,
                completed: true,
                updated_at: 100,
            },
            Mutation::ItemDelete { id: item_c, list_id },
        ];

        let result = dedup_item_mutations(mutations, &[]);

        assert_eq!(
            result.len(),
            3,
            "Three mutations each targeting a different item must all survive"
        );
    }

    /// Two `ItemUpdateTitle` mutations for the *same* item: only the last should
    /// survive (last-write-wins dedup within a batch).
    #[test]
    fn test_dedup_same_type_same_item_keeps_last() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutations = vec![
            Mutation::ItemUpdateTitle {
                id: item_id,
                list_id,
                title: "First title".to_string(),
                updated_at: 100,
            },
            Mutation::ItemUpdateTitle {
                id: item_id,
                list_id,
                title: "Second title".to_string(),
                updated_at: 200,
            },
        ];

        let result = dedup_item_mutations(mutations, &[]);

        assert_eq!(
            result.len(),
            1,
            "Two title updates for the same item should collapse to one"
        );
        match &result[0] {
            Mutation::ItemUpdateTitle { title, .. } => {
                assert_eq!(title, "Second title", "Last mutation wins within a batch");
            }
            other => panic!("Expected ItemUpdateTitle, got {:?}", other),
        }
    }

    /// `ItemUpdateTitle` and `ItemSetComplete` for the *same* item are different
    /// mutation types and must both be kept — they update independent fields.
    #[test]
    fn test_dedup_different_types_same_item_both_survive() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutations = vec![
            Mutation::ItemUpdateTitle {
                id: item_id,
                list_id,
                title: "Title".to_string(),
                updated_at: 100,
            },
            Mutation::ItemSetComplete {
                id: item_id,
                list_id,
                completed: true,
                updated_at: 100,
            },
        ];

        let result = dedup_item_mutations(mutations, &[]);

        assert_eq!(
            result.len(),
            2,
            "Title update and complete update for the same item target different fields \
             and must both survive"
        );
    }

    /// `ItemAdd` for an item that already exists locally should be filtered out.
    #[test]
    fn test_dedup_item_add_existing_filtered() {
        let list_id = Uuid::now_v7();
        let existing_id = Uuid::now_v7();

        let mutations = vec![Mutation::ItemAdd(make_item_for_dedup(existing_id, list_id))];

        let result = dedup_item_mutations(mutations, &[existing_id]);

        assert_eq!(result.len(), 0, "ItemAdd for already-present item must be filtered out");
    }

    /// `ItemAdd` for a new item (not in existing_item_ids) should be kept.
    #[test]
    fn test_dedup_item_add_new_kept() {
        let list_id = Uuid::now_v7();
        let new_id = Uuid::now_v7();

        let mutations = vec![Mutation::ItemAdd(make_item_for_dedup(new_id, list_id))];

        let result = dedup_item_mutations(mutations, &[]);

        assert_eq!(result.len(), 1, "ItemAdd for a new item should be kept");
    }

    /// Multiple `ItemUpdatePosition` mutations for the same item: only the last
    /// should survive.
    #[test]
    fn test_dedup_position_updates_same_item_keeps_last() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutations = vec![
            Mutation::ItemUpdatePosition {
                id: item_id,
                list_id,
                position: key(1.0),
                updated_at: 100,
            },
            Mutation::ItemUpdatePosition {
                id: item_id,
                list_id,
                position: key(5.0),
                updated_at: 200,
            },
        ];

        let result = dedup_item_mutations(mutations, &[]);

        assert_eq!(
            result.len(),
            1,
            "Duplicate position updates for same item collapse to one"
        );
        match &result[0] {
            Mutation::ItemUpdatePosition { position, .. } => {
                assert_eq!(*position, key(5.0), "Last position update wins");
            }
            other => panic!("Expected ItemUpdatePosition, got {:?}", other),
        }
    }

    /// An empty input yields an empty output.
    #[test]
    fn test_dedup_empty_input() {
        let result = dedup_item_mutations(vec![], &[]);
        assert_eq!(result.len(), 0);
    }

    // ── apply_to_items / apply_to_lists: timestamp preservation ──────────────
    //
    // Before fix: apply_to_items and apply_to_lists called current_timestamp_ms()
    // when applying update mutations, overwriting the mutation's own timestamp
    // with the local clock. This destroys the information needed for LWW.
    //
    // After fix: update mutation variants carry `updated_at: i64`. The apply
    // methods copy that field to the item/list, preserving the original timestamp.
    //
    // These tests will fail to compile until `updated_at` is added to the update
    // variants, and fail at runtime until apply_to_items/apply_to_lists use it.

    #[test]
    fn test_apply_item_update_title_uses_mutation_timestamp() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();
        let mutation_ts = 42_000i64; // sentinel: far in the past, never returned by current_timestamp_ms
        let mut items = vec![Item {
            id: item_id,
            list_id,
            title: "Old".to_string(),
            completed: false,
            position: key(1.0),
            updated_at: 1_000,
        }];

        Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "New".to_string(),
            updated_at: mutation_ts,
        }
        .apply_to_items(&mut items);

        assert_eq!(items[0].title, "New");
        assert_eq!(
            items[0].updated_at, mutation_ts,
            "apply_to_items must use the mutation's timestamp, not current_timestamp_ms()"
        );
    }

    #[test]
    fn test_apply_item_set_complete_uses_mutation_timestamp() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();
        let mutation_ts = 43_000i64;
        let mut items = vec![Item {
            id: item_id,
            list_id,
            title: "Task".to_string(),
            completed: false,
            position: key(1.0),
            updated_at: 1_000,
        }];

        Mutation::ItemSetComplete {
            id: item_id,
            list_id,
            completed: true,
            updated_at: mutation_ts,
        }
        .apply_to_items(&mut items);

        assert!(items[0].completed);
        assert_eq!(
            items[0].updated_at, mutation_ts,
            "apply_to_items must use the mutation's timestamp, not current_timestamp_ms()"
        );
    }

    #[test]
    fn test_apply_item_update_position_uses_mutation_timestamp() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();
        let mutation_ts = 44_000i64;
        let mut items = vec![Item {
            id: item_id,
            list_id,
            title: "Item".to_string(),
            completed: false,
            position: key(1.0),
            updated_at: 1_000,
        }];

        Mutation::ItemUpdatePosition {
            id: item_id,
            list_id,
            position: key(5.0),
            updated_at: mutation_ts,
        }
        .apply_to_items(&mut items);

        assert_eq!(items[0].position, key(5.0));
        assert_eq!(
            items[0].updated_at, mutation_ts,
            "apply_to_items must use the mutation's timestamp, not current_timestamp_ms()"
        );
    }

    #[test]
    fn test_apply_list_update_name_uses_mutation_timestamp() {
        let list_id = Uuid::now_v7();
        let mutation_ts = 45_000i64;
        let mut lists = vec![List {
            id: list_id,
            name: "Old Name".to_string(),
            created_at: 1_000,
            updated_at: 1_000,
            position: key(1.0),
            is_default: false,
        }];

        Mutation::ListUpdateName {
            id: list_id,
            name: "New Name".to_string(),
            updated_at: mutation_ts,
        }
        .apply_to_lists(&mut lists);

        assert_eq!(lists[0].name, "New Name");
        assert_eq!(
            lists[0].updated_at, mutation_ts,
            "apply_to_lists must use the mutation's timestamp, not current_timestamp_ms()"
        );
    }

    #[test]
    fn test_apply_list_update_position_uses_mutation_timestamp() {
        let list_id = Uuid::now_v7();
        let mutation_ts = 46_000i64;
        let mut lists = vec![List {
            id: list_id,
            name: "List".to_string(),
            created_at: 1_000,
            updated_at: 1_000,
            position: key(1.0),
            is_default: false,
        }];

        Mutation::ListUpdatePosition {
            id: list_id,
            position: key(99.0),
            updated_at: mutation_ts,
        }
        .apply_to_lists(&mut lists);

        assert_eq!(lists[0].position, key(99.0));
        assert_eq!(
            lists[0].updated_at, mutation_ts,
            "apply_to_lists must use the mutation's timestamp, not current_timestamp_ms()"
        );
    }

    // ── next_item_position ────────────────────────────────────────────────────

    /// Regression test: a high-positioned item in another list must not inflate
    /// the position assigned to a new item in the target list.
    ///
    /// Before the fix, `next_item_position` folded over *all* items regardless
    /// of list, so list A's item at 100.0 would cause the result to be 101.0
    /// instead of the correct 3.0.
    #[test]
    fn test_next_item_position_not_inflated_by_other_list() {
        let list_a = Uuid::now_v7();
        let list_b = Uuid::now_v7();

        let all_items = vec![
            make_item(Uuid::now_v7(), list_a, 100.0), // list A — high position
            make_item(Uuid::now_v7(), list_b, 1.0),
            make_item(Uuid::now_v7(), list_b, 2.0),
        ];

        let pos = next_item_position(&all_items, list_b);

        assert!(pos > key(2.0) && pos < key(100.0), "{pos}");
    }

    /// After the fix, next_item_position must use only the target list's items.
    #[test]
    fn test_next_item_position_uses_current_list_only() {
        let list_a = Uuid::now_v7();
        let list_b = Uuid::now_v7();

        let all_items = vec![
            make_item(Uuid::now_v7(), list_a, 100.0),
            make_item(Uuid::now_v7(), list_b, 1.0),
            make_item(Uuid::now_v7(), list_b, 2.0),
        ];

        let pos = next_item_position(&all_items, list_b);

        assert!(pos > key(2.0) && pos < key(100.0), "{pos}");
    }

    /// Empty list: should return 1.0 (the conventional first position).
    #[test]
    fn test_next_item_position_empty_list() {
        let list_id = Uuid::now_v7();
        let other_list = Uuid::now_v7();

        // Items exist in a different list, but the target list is empty.
        let items = vec![make_item(Uuid::now_v7(), other_list, 5.0)];

        let pos = next_item_position(&items, list_id);

        assert_eq!(pos, fractional::first_key());
    }

    /// Single existing item: new item should be placed directly after it.
    #[test]
    fn test_next_item_position_single_item() {
        let list_id = Uuid::now_v7();
        let items = vec![make_item(Uuid::now_v7(), list_id, 7.5)];

        let pos = next_item_position(&items, list_id);

        assert!(pos > key(7.5), "{pos}");
    }

    // ── calculate_reorder_position ────────────────────────────────────────────

    fn make_item(id: Uuid, list_id: Uuid, position: f64) -> Item {
        let position_key = key(position);
        Item {
            id,
            list_id,
            title: format!("item-{position}"),
            completed: false,
            position: position_key,
            updated_at: 0,
        }
    }

    #[test]
    fn test_reorder_same_index_is_noop() {
        let list_id = Uuid::now_v7();
        let items = vec![
            make_item(Uuid::now_v7(), list_id, 1.0),
            make_item(Uuid::now_v7(), list_id, 2.0),
        ];
        assert!(
            calculate_reorder_position(&items, 0, 0).is_none(),
            "Moving to same index should return None"
        );
        assert!(
            calculate_reorder_position(&items, 1, 1).is_none(),
            "Moving to same index should return None"
        );
    }

    #[test]
    fn test_reorder_out_of_bounds_old_index() {
        let list_id = Uuid::now_v7();
        let items = vec![
            make_item(Uuid::now_v7(), list_id, 1.0),
            make_item(Uuid::now_v7(), list_id, 2.0),
        ];
        assert!(
            calculate_reorder_position(&items, 99, 0).is_none(),
            "Out-of-bounds old_idx should return None"
        );
    }

    #[test]
    fn test_reorder_move_to_start() {
        let list_id = Uuid::now_v7();
        let id0 = Uuid::now_v7();
        let items = vec![
            make_item(Uuid::now_v7(), list_id, 1.0),
            make_item(Uuid::now_v7(), list_id, 2.0),
            make_item(id0, list_id, 3.0), // this item moves to position 0
        ];
        let (moved_id, pos) = calculate_reorder_position(&items, 2, 0).expect("Should return a result");
        assert_eq!(moved_id, id0, "Should identify the dragged item");
        assert!(pos < key(1.0), "{pos}");
    }

    #[test]
    fn test_reorder_move_to_end() {
        let list_id = Uuid::now_v7();
        let id0 = Uuid::now_v7();
        let items = vec![
            make_item(id0, list_id, 1.0), // this item moves to the end
            make_item(Uuid::now_v7(), list_id, 2.0),
            make_item(Uuid::now_v7(), list_id, 3.0),
        ];
        let (moved_id, pos) = calculate_reorder_position(&items, 0, 2).expect("Should return a result");
        assert_eq!(moved_id, id0, "Should identify the dragged item");
        assert!(pos > key(3.0), "{pos}");
    }

    #[test]
    fn test_reorder_move_between_items() {
        let list_id = Uuid::now_v7();
        let id_first = Uuid::now_v7();
        let items = vec![
            make_item(id_first, list_id, 1.0), // dragged item
            make_item(Uuid::now_v7(), list_id, 3.0),
            make_item(Uuid::now_v7(), list_id, 5.0),
        ];
        // Move item at index 0 to between index 1 and index 2 (new_idx = 2)
        // new_idx=2 is the last position (len-1 = 2), so it goes to end
        // Instead test: move last item (idx=2) to between first two (new_idx=1)
        let id_last = items[2].id;
        let (moved_id, pos) = calculate_reorder_position(&items, 2, 1).expect("Should return a result");
        assert_eq!(moved_id, id_last, "Should identify the dragged item");
        // Midpoint of items[0].position=1.0 and items[1].position=3.0 = 2.0
        assert!(pos > key(1.0) && pos < key(3.0), "{pos}");
    }

    #[test]
    fn test_reorder_move_down_one_step_lands_after_successor() {
        let list_id = Uuid::now_v7();
        let id_a = Uuid::now_v7();
        let items = vec![
            make_item(id_a, list_id, 1.0),
            make_item(Uuid::now_v7(), list_id, 2.0),
            make_item(Uuid::now_v7(), list_id, 3.0),
        ];
        let (moved_id, pos) = calculate_reorder_position(&items, 0, 1).expect("Should return a result");
        assert_eq!(moved_id, id_a);
        assert!(pos > key(2.0) && pos < key(3.0), "{pos}");
    }

    #[test]
    fn test_reorder_move_up_one_step_lands_before_predecessor() {
        let list_id = Uuid::now_v7();
        let items = vec![
            make_item(Uuid::now_v7(), list_id, 1.0),
            make_item(Uuid::now_v7(), list_id, 2.0),
            make_item(Uuid::now_v7(), list_id, 3.0),
        ];
        let (moved_id, pos) = calculate_reorder_position(&items, 2, 1).expect("Should return a result");
        assert_eq!(moved_id, items[2].id);
        assert!(pos > key(1.0) && pos < key(2.0), "{pos}");
    }

    #[test]
    fn test_reorder_every_move_reproduces_the_target_order() {
        let list_id = Uuid::now_v7();
        let items: Vec<Item> = (1..=4).map(|p| make_item(Uuid::now_v7(), list_id, p as f64)).collect();
        for old in 0..4 {
            for new in 0..4 {
                if old == new {
                    continue;
                }
                let (id, pos) = calculate_reorder_position(&items, old, new).unwrap();
                let mut after: Vec<(String, Uuid)> = items
                    .iter()
                    .map(|i| {
                        if i.id == id {
                            (pos.clone(), i.id)
                        } else {
                            (i.position.clone(), i.id)
                        }
                    })
                    .collect();
                after.sort();
                let order: Vec<Uuid> = after.into_iter().map(|(_, id)| id).collect();
                let mut expected: Vec<Uuid> = items.iter().map(|i| i.id).collect();
                let moved = expected.remove(old);
                expected.insert(new, moved);
                assert_eq!(order, expected, "move {old} -> {new}");
            }
        }
    }

    #[test]
    fn test_reorder_unfiltered_items_returns_item_from_wrong_list() {
        let list_a_id = Uuid::now_v7();
        let list_b_id = Uuid::now_v7();

        let a1_id = Uuid::now_v7();
        let b1_id = Uuid::now_v7();
        let b2_id = Uuid::now_v7();

        // Items as they exist in the store: list A items first, then list B.
        // The user is viewing list B. DOM shows [b1, b2] at indices 0 and 1.
        // SortableJS reports old_index=0, new_index=1.
        let all_items = vec![
            make_item(a1_id, list_a_id, 1.0), // index 0 — wrong list!
            make_item(Uuid::now_v7(), list_a_id, 2.0),
            make_item(Uuid::now_v7(), list_a_id, 3.0),
            make_item(b1_id, list_b_id, 1.0), // index 3 — what user dragged
            make_item(b2_id, list_b_id, 2.0),
        ];

        let (moved_id, _) = calculate_reorder_position(&all_items, 0, 1).expect("Should return a result");

        // BUG: this returns a1_id (from list A) instead of b1_id (from list B).
        // The test asserts the *observed buggy behaviour* to document the problem.
        assert_eq!(
            moved_id, a1_id,
            "Bug: unfiltered all_items causes item from wrong list to be moved"
        );
        assert_ne!(
            moved_id, b1_id,
            "Bug: the item the user actually dragged (b1) is NOT what gets moved"
        );
    }

    /// Validates the fix: filtering items to the current list before calling
    /// calculate_reorder_position returns the correct item.
    #[test]
    fn test_reorder_filtered_items_returns_item_from_current_list() {
        let list_a_id = Uuid::now_v7();
        let list_b_id = Uuid::now_v7();

        let b1_id = Uuid::now_v7();
        let b2_id = Uuid::now_v7();

        // Same scenario: list A has 3 items, list B has 2 items.
        // User is viewing list B and drags DOM index 0 to index 1.
        let all_items = vec![
            make_item(Uuid::now_v7(), list_a_id, 1.0),
            make_item(Uuid::now_v7(), list_a_id, 2.0),
            make_item(Uuid::now_v7(), list_a_id, 3.0),
            make_item(b1_id, list_b_id, 1.0),
            make_item(b2_id, list_b_id, 2.0),
        ];

        // Fix: filter to current list before passing to calculate_reorder_position.
        let mut list_b_items: Vec<Item> = all_items.into_iter().filter(|i| i.list_id == list_b_id).collect();
        list_b_items.sort_by(|a, b| a.position.cmp(&b.position));

        let (moved_id, pos) = calculate_reorder_position(&list_b_items, 0, 1).expect("Should return a result");

        // Fix: returns the correct item from list B.
        assert_eq!(moved_id, b1_id, "Should move b1 (the item the user dragged)");
        // b1 moved to after b2 (the only other item), so pos > b2.position = 2.0
        assert!(pos > key(2.0), "{pos}");
    }

    // ── merge_items_lww ───────────────────────────────────────────────────────
    //
    // Before fix: the items merge in store.rs kept the local version for any
    // item that existed on both sides, ignoring the server's timestamp entirely.
    // The canonical failing case: server has a newer edit → it was silently
    // discarded, so the client never converges to the authoritative value.
    //
    // After fix: merge_items_lww compares updated_at and keeps whichever is
    // newer.  These tests drive that behaviour directly.

    fn make_merge_item(id: Uuid, list_id: Uuid, title: &str, updated_at: i64, position: f64) -> Item {
        Item {
            id,
            list_id,
            title: title.to_string(),
            completed: false,
            position: key(position),
            updated_at,
        }
    }

    fn make_merge_list(id: Uuid, name: &str, updated_at: i64, position: f64) -> List {
        List {
            id,
            name: name.to_string(),
            created_at: 0,
            updated_at,
            position: key(position),
            is_default: false,
        }
    }

    /// Key regression: server has a newer edit — server version must win.
    /// Old code: always kept local → test would fail (local "old" title preserved).
    #[test]
    fn test_merge_items_server_newer_wins() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();

        let local = vec![make_merge_item(item_id, list_id, "local-old", 100, 1.0)];
        let server = vec![make_merge_item(item_id, list_id, "server-new", 200, 1.0)];

        let result = merge_items_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].title, "server-new",
            "server item with later updated_at must overwrite local version"
        );
        assert_eq!(result[0].updated_at, 200);
    }

    /// Local has a newer edit — local version must be preserved.
    /// Old code: also kept local, so this was accidentally correct.
    #[test]
    fn test_merge_items_local_newer_wins() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();

        let local = vec![make_merge_item(item_id, list_id, "local-new", 200, 1.0)];
        let server = vec![make_merge_item(item_id, list_id, "server-old", 100, 1.0)];

        let result = merge_items_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].title, "local-new",
            "local item with later updated_at must be kept"
        );
        assert_eq!(result[0].updated_at, 200);
    }

    /// Equal timestamps: local version kept (no-op tie-break preference).
    #[test]
    fn test_merge_items_equal_timestamp_keeps_local() {
        let list_id = Uuid::now_v7();
        let item_id = Uuid::now_v7();

        let local = vec![make_merge_item(item_id, list_id, "local", 100, 1.0)];
        let server = vec![make_merge_item(item_id, list_id, "server", 100, 1.0)];

        let result = merge_items_lww(local, server);

        assert_eq!(result[0].title, "local", "tie in timestamp keeps local version");
    }

    /// Item only on server: must be added to the merged result.
    #[test]
    fn test_merge_items_server_only_added() {
        let list_id = Uuid::now_v7();
        let server_id = Uuid::now_v7();

        let local: Vec<Item> = vec![];
        let server = vec![make_merge_item(server_id, list_id, "server-only", 100, 1.0)];

        let result = merge_items_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, server_id);
    }

    /// Item only locally (offline-created): must survive the merge.
    #[test]
    fn test_merge_items_local_only_kept() {
        let list_id = Uuid::now_v7();
        let local_id = Uuid::now_v7();

        let local = vec![make_merge_item(local_id, list_id, "local-only", 100, 1.0)];
        let server: Vec<Item> = vec![];

        let result = merge_items_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, local_id);
    }

    /// Result is sorted by position after merge.
    #[test]
    fn test_merge_items_result_sorted_by_position() {
        let list_id = Uuid::now_v7();
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let c = Uuid::now_v7();

        // local has a (pos 3) and b (pos 1); server adds c (pos 2)
        let local = vec![
            make_merge_item(a, list_id, "a", 100, 3.0),
            make_merge_item(b, list_id, "b", 100, 1.0),
        ];
        let server = vec![make_merge_item(c, list_id, "c", 100, 2.0)];

        let result = merge_items_lww(local, server);

        assert_eq!(result.len(), 3);
        assert!(
            result[0].position <= result[1].position && result[1].position <= result[2].position,
            "result must be sorted by position"
        );
    }

    // ── merge_lists_lww ───────────────────────────────────────────────────────
    //
    // Before fix: the lists merge in store.rs unconditionally took the backend
    // (server) version for any list that existed on both sides.  The canonical
    // failing case: local has a newer rename → it was silently overwritten by
    // the server's stale version.
    //
    // After fix: merge_lists_lww uses the same LWW rule as merge_items_lww.

    /// Key regression: local has a newer rename — local version must win.
    /// Old code: server always won → test would fail (server "old" name preserved).
    #[test]
    fn test_merge_lists_local_newer_wins() {
        let list_id = Uuid::now_v7();

        let local = vec![make_merge_list(list_id, "local-new", 200, 1.0)];
        let server = vec![make_merge_list(list_id, "server-old", 100, 1.0)];

        let result = merge_lists_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].name, "local-new",
            "local list with later updated_at must be kept"
        );
    }

    /// Server has a newer edit — server version must win.
    /// Old code: server always won, so this was accidentally correct.
    #[test]
    fn test_merge_lists_server_newer_wins() {
        let list_id = Uuid::now_v7();

        let local = vec![make_merge_list(list_id, "local-old", 100, 1.0)];
        let server = vec![make_merge_list(list_id, "server-new", 200, 1.0)];

        let result = merge_lists_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].name, "server-new",
            "server list with later updated_at must overwrite local version"
        );
    }

    /// List only on server: must be added.
    #[test]
    fn test_merge_lists_server_only_added() {
        let server_id = Uuid::now_v7();

        let local: Vec<List> = vec![];
        let server = vec![make_merge_list(server_id, "server-only", 100, 1.0)];

        let result = merge_lists_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, server_id);
    }

    /// List only locally (offline-created): must survive.
    #[test]
    fn test_merge_lists_local_only_kept() {
        let local_id = Uuid::now_v7();

        let local = vec![make_merge_list(local_id, "local-only", 100, 1.0)];
        let server: Vec<List> = vec![];

        let result = merge_lists_lww(local, server);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, local_id);
    }

    // ── item_mutation_wins_lww ────────────────────────────────────────────────
    //
    // Before fix: apply_server_mutations applied all incoming update mutations
    // unconditionally. If the local item had been updated offline (newer
    // updated_at), the server's stale mutation would overwrite it.
    //
    // After fix: apply_server_mutations calls item_mutation_wins_lww before
    // calling apply_to_items. The function returns false for stale mutations
    // (mutation.updated_at <= local.updated_at), causing them to be skipped.
    //
    // These tests drive the guard function's logic directly.

    /// Key regression: server mutation is older — must be skipped.
    #[test]
    fn test_item_mutation_wins_server_older_skipped() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();
        let stale = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "stale".to_string(),
            updated_at: 100,
        };
        // Local item is newer (200 > 100) — mutation must NOT be applied.
        assert!(
            !item_mutation_wins_lww(&stale, Some(200)),
            "stale server mutation must be skipped when local is newer"
        );
    }

    /// Server mutation is newer — must be applied.
    #[test]
    fn test_item_mutation_wins_server_newer_applied() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();
        let fresh = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "fresh".to_string(),
            updated_at: 200,
        };
        assert!(
            item_mutation_wins_lww(&fresh, Some(100)),
            "fresh server mutation must be applied when server is newer"
        );
    }

    /// Equal timestamps: skip (ties keep local, consistent with merge_items_lww).
    #[test]
    fn test_item_mutation_wins_equal_timestamp_skipped() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();
        let m = Mutation::ItemSetComplete {
            id: item_id,
            list_id,
            completed: true,
            updated_at: 100,
        };
        assert!(
            !item_mutation_wins_lww(&m, Some(100)),
            "equal timestamp must skip the server mutation (local wins ties)"
        );
    }

    /// No local item (None): always apply (will be a no-op in apply_to_items).
    #[test]
    fn test_item_mutation_wins_no_local_item_always_applies() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();
        let m = Mutation::ItemUpdateTitle {
            id: item_id,
            list_id,
            title: "title".to_string(),
            updated_at: 1,
        };
        assert!(
            item_mutation_wins_lww(&m, None),
            "None local means item absent — mutation should be attempted"
        );
    }

    /// ItemAdd always returns true regardless of local timestamp.
    #[test]
    fn test_item_mutation_wins_item_add_always_applies() {
        let list_id = Uuid::now_v7();
        let m = Mutation::ItemAdd(Item {
            id: Uuid::now_v7(),
            list_id,
            title: "new".to_string(),
            completed: false,
            position: key(1.0),
            updated_at: 1,
        });
        // Even with a very high local_updated_at the add is always permitted.
        assert!(item_mutation_wins_lww(&m, Some(i64::MAX)));
    }

    /// ItemDelete always returns true regardless of local timestamp.
    #[test]
    fn test_item_mutation_wins_item_delete_always_applies() {
        let m = Mutation::ItemDelete {
            id: Uuid::now_v7(),
            list_id: Uuid::now_v7(),
        };
        assert!(item_mutation_wins_lww(&m, Some(i64::MAX)));
    }

    // ── list_mutation_wins_lww ────────────────────────────────────────────────

    /// Key regression: server list mutation is older — must be skipped.
    #[test]
    fn test_list_mutation_wins_server_older_skipped() {
        let list_id = Uuid::now_v7();
        let stale = Mutation::ListUpdateName {
            id: list_id,
            name: "stale".to_string(),
            updated_at: 100,
        };
        assert!(
            !list_mutation_wins_lww(&stale, Some(200)),
            "stale server list mutation must be skipped when local is newer"
        );
    }

    /// Server list mutation is newer — must be applied.
    #[test]
    fn test_list_mutation_wins_server_newer_applied() {
        let list_id = Uuid::now_v7();
        let fresh = Mutation::ListUpdateName {
            id: list_id,
            name: "fresh".to_string(),
            updated_at: 200,
        };
        assert!(
            list_mutation_wins_lww(&fresh, Some(100)),
            "fresh server list mutation must be applied when server is newer"
        );
    }

    /// Equal timestamps: skip.
    #[test]
    fn test_list_mutation_wins_equal_timestamp_skipped() {
        let list_id = Uuid::now_v7();
        let m = Mutation::ListUpdatePosition {
            id: list_id,
            position: key(5.0),
            updated_at: 100,
        };
        assert!(!list_mutation_wins_lww(&m, Some(100)));
    }

    /// ListAdd always returns true.
    #[test]
    fn test_list_mutation_wins_list_add_always_applies() {
        let m = Mutation::ListAdd(List {
            id: Uuid::now_v7(),
            name: "new".to_string(),
            created_at: 0,
            updated_at: 1,
            position: key(1.0),
            is_default: false,
        });
        assert!(list_mutation_wins_lww(&m, Some(i64::MAX)));
    }

    /// ListDelete always returns true.
    #[test]
    fn test_list_mutation_wins_list_delete_always_applies() {
        let m = Mutation::ListDelete(Uuid::now_v7());
        assert!(list_mutation_wins_lww(&m, Some(i64::MAX)));
    }

    // ---- WsMessage wire format ----

    #[test]
    fn test_ws_message_mutated_round_trips_with_seq() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();
        let msg = WsMessage::Mutated {
            mutation: Mutation::ItemDelete { id: item_id, list_id },
            seq: 7,
            device_id: "test-device".to_string(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"Mutated""#), "{json}");
        assert!(json.contains(r#""seq":7"#), "{json}");
        let decoded: WsMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(decoded, WsMessage::Mutated { seq: 7, .. }));

        let client = WsMessage::Mutate {
            mutation: Mutation::ItemDelete { id: item_id, list_id },
            device_id: "test-device".to_string(),
        };
        let json = serde_json::to_string(&client).unwrap();
        assert!(json.contains(r#""type":"Mutate""#), "{json}");
        assert!(matches!(
            serde_json::from_str::<WsMessage>(&json).unwrap(),
            WsMessage::Mutate { .. }
        ));
    }

    #[test]
    fn test_sync_response_round_trips_snapshot_and_cursor() {
        let list = List::new("Groceries", fractional::first_key(), false);
        let item = Item::new_with_timestamp(list.id, "Milk", fractional::first_key(), 1);
        let response = SyncResponse {
            mutations: vec![],
            cursor: 42,
            snapshot: Some(Snapshot {
                list: list.clone(),
                items: vec![item.clone()],
            }),
            reset: true,
            protocol: PROTOCOL_VERSION,
        };
        let json = serde_json::to_string(&response).unwrap();
        let decoded: SyncResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.cursor, 42);
        assert!(decoded.reset);
        assert_eq!(decoded.snapshot.unwrap().items, vec![item]);

        let request: SyncRequest = serde_json::from_str(r#"{"mutations":[],"since":null}"#).unwrap();
        assert_eq!(request.since, None);
        assert_eq!(request.device_id, None);
        assert_eq!(request.protocol, 0, "clients from before versioning report protocol 0");
        assert_eq!(decoded.protocol, PROTOCOL_VERSION);
        assert_eq!(
            check_protocol(PROTOCOL_VERSION, PROTOCOL_VERSION),
            ProtocolCheck::Compatible
        );
        assert_eq!(check_protocol(0, PROTOCOL_VERSION), ProtocolCheck::ClientOutdated);
        assert_eq!(
            check_protocol(PROTOCOL_VERSION + 1, PROTOCOL_VERSION),
            ProtocolCheck::ServerOutdated
        );
    }

    #[test]
    fn test_ws_message_resync_required_round_trip() {
        let msg = WsMessage::ResyncRequired { missed: 42 };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"ResyncRequired""#), "{}", json);
        assert!(json.contains(r#""missed":42"#), "{}", json);

        let decoded: WsMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(decoded, WsMessage::ResyncRequired { missed: 42 }));
    }

    /// `WsMessage::Ping` and `Pong` must round-trip cleanly.
    #[test]
    fn test_ws_message_ping_pong_round_trip() {
        let ping_json = serde_json::to_string(&WsMessage::Ping).unwrap();
        assert!(ping_json.contains(r#""type":"Ping""#), "{}", ping_json);

        let pong_json = serde_json::to_string(&WsMessage::Pong).unwrap();
        assert!(pong_json.contains(r#""type":"Pong""#), "{}", pong_json);

        let decoded_ping: WsMessage = serde_json::from_str(&ping_json).unwrap();
        assert!(matches!(decoded_ping, WsMessage::Ping));

        let decoded_pong: WsMessage = serde_json::from_str(&pong_json).unwrap();
        assert!(matches!(decoded_pong, WsMessage::Pong));
    }

    // ── Input validation ─────────────────────────────────────────────────────

    #[test]
    fn test_validate_text_accepts_normal_and_max_length() {
        assert!(validate_text("t", "Buy milk").is_ok());
        assert!(validate_text("t", "").is_ok());
        assert!(validate_text("t", "tab\tok").is_ok());
        let max = "x".repeat(MAX_TEXT_LEN);
        assert!(validate_text("t", &max).is_ok());
    }

    #[test]
    fn test_validate_text_rejects_too_long_and_control_chars() {
        let too_long = "x".repeat(MAX_TEXT_LEN + 1);
        assert!(validate_text("t", &too_long).is_err());
        assert!(validate_text("t", "a\u{0000}b").is_err());
        assert!(validate_text("t", "line\nbreak").is_err());
    }

    #[test]
    fn test_validate_position_requires_a_valid_order_key() {
        assert!(validate_position("p", "a0").is_ok());
        assert!(validate_position("p", &key(1.5)).is_ok());
        assert!(validate_position("p", "").is_err());
        assert!(validate_position("p", "1.5").is_err());
        assert!(validate_position("p", "a00").is_err());
    }

    #[test]
    fn test_mutation_validate_covers_every_user_field() {
        let list_id = Uuid::now_v7();
        let ok_item = Item::new_with_timestamp(list_id, "Milk", key(1.0), 1);
        assert!(Mutation::ItemAdd(ok_item.clone()).validate().is_ok());

        let mut bad_title = ok_item.clone();
        bad_title.title = "x".repeat(MAX_TEXT_LEN + 1);
        assert!(Mutation::ItemAdd(bad_title).validate().is_err());

        let mut bad_pos = ok_item.clone();
        bad_pos.position = "not a key".to_string();
        assert!(Mutation::ItemAdd(bad_pos).validate().is_err());

        assert!(
            Mutation::ItemUpdatePosition {
                id: ok_item.id,
                list_id,
                position: "a00".to_string(),
                updated_at: 2,
            }
            .validate()
            .is_err()
        );
        assert!(
            Mutation::ListUpdateName {
                id: list_id,
                name: "a\u{0007}".to_string(),
                updated_at: 2,
            }
            .validate()
            .is_err()
        );
        assert!(Mutation::ListDelete(list_id).validate().is_ok());
        assert!(
            Mutation::ItemDelete {
                id: ok_item.id,
                list_id
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn test_next_updated_at_is_strictly_after_what_was_seen_and_not_behind_the_clock() {
        let now = current_timestamp_ms();
        assert!(next_updated_at(0) >= now);
        let future = now + 10 * 60 * 1_000;
        assert_eq!(
            next_updated_at(future),
            future + 1,
            "a lagging clock still produces a newer stamp"
        );
        assert!(item_mutation_wins_lww(
            &Mutation::ItemSetComplete {
                id: Uuid::now_v7(),
                list_id: Uuid::now_v7(),
                completed: true,
                updated_at: next_updated_at(future),
            },
            Some(future)
        ));
        assert_eq!(next_updated_at(i64::MAX), i64::MAX);
    }
}
