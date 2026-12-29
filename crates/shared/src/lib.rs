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

/// When each independently resolved field of an [`Item`] was last written (ms since the
/// Unix epoch). Conflicts are last-write-wins per field, so completing an item on one
/// device and editing its notes on another keeps both.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FieldTimes {
    pub title: i64,
    pub completed: i64,
    pub notes: i64,
    pub position: i64,
}

impl FieldTimes {
    pub fn all(at: i64) -> Self {
        Self {
            title: at,
            completed: at,
            notes: at,
            position: at,
        }
    }

    pub fn latest(&self) -> i64 {
        let Self {
            title,
            completed,
            notes,
            position,
        } = *self;
        title.max(completed).max(notes).max(position)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "StoredItem")]
pub struct Item {
    pub id: Uuid,
    pub list_id: Uuid, // Required, non-null
    pub title: String,
    pub completed: bool,
    pub position: String,
    /// Free-form, multi-line detail; empty when there is none.
    pub notes: String,
    /// The latest of `field_times`; new edits are stamped after it (see [`next_updated_at`]).
    pub updated_at: i64,
    pub field_times: FieldTimes,
}

/// What an [`Item`] is read from: where `field_times` is missing, every field was last written at `updated_at`.
#[derive(Deserialize)]
struct StoredItem {
    id: Uuid,
    list_id: Uuid,
    title: String,
    completed: bool,
    position: String,
    #[serde(default)]
    notes: String,
    updated_at: i64,
    #[serde(default)]
    field_times: Option<FieldTimes>,
}

impl From<StoredItem> for Item {
    fn from(stored: StoredItem) -> Self {
        let field_times = stored.field_times.unwrap_or_else(|| FieldTimes::all(stored.updated_at));
        Self {
            id: stored.id,
            list_id: stored.list_id,
            title: stored.title,
            completed: stored.completed,
            position: stored.position,
            notes: stored.notes,
            updated_at: field_times.latest(),
            field_times,
        }
    }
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
            notes: String::new(),
            updated_at,
            field_times: FieldTimes::all(updated_at),
        }
    }

    /// Write one field if `at` is strictly later than its last write; ties keep what is there.
    pub fn set(&mut self, field: ItemField, at: i64) {
        fn write<T>(current: &mut T, written_at: &mut i64, value: T, at: i64) {
            if *written_at < at {
                *current = value;
                *written_at = at;
            }
        }
        let times = &mut self.field_times;
        match field {
            ItemField::Title(v) => write(&mut self.title, &mut times.title, v, at),
            ItemField::Completed(v) => write(&mut self.completed, &mut times.completed, v, at),
            ItemField::Position(v) => write(&mut self.position, &mut times.position, v, at),
            ItemField::Notes(v) => write(&mut self.notes, &mut times.notes, v, at),
        }
        self.updated_at = times.latest();
    }

    /// Every field with the time it was last written.
    pub fn into_fields(self) -> [(ItemField, i64); 4] {
        // No `..`: a new field must not compile until it is listed below.
        let Item {
            id: _,
            list_id: _,
            title,
            completed,
            position,
            notes,
            updated_at: _,
            field_times: times,
        } = self;
        [
            (ItemField::Title(title), times.title),
            (ItemField::Completed(completed), times.completed),
            (ItemField::Notes(notes), times.notes),
            (ItemField::Position(position), times.position),
        ]
    }

    /// Take each field of `other` that was written strictly later than ours; ties keep ours.
    pub fn merge_newer_fields(&mut self, other: Item) {
        for (field, at) in other.into_fields() {
            self.set(field, at);
        }
    }
}

/// A new value for one independently resolved field of an [`Item`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ItemField {
    Title(String),
    Completed(bool),
    Position(String),
    Notes(String),
}

impl ItemField {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            ItemField::Title(title) => validate_text("item title", title),
            ItemField::Completed(_) => Ok(()),
            ItemField::Position(position) => validate_position("item position", position),
            ItemField::Notes(notes) => validate_notes(notes),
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

/// A new value for one field of a [`List`], which resolves as a whole: setting one field also beats
/// older writes to the others.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ListField {
    Name(String),
    Position(String),
}

impl ListField {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            ListField::Name(name) => validate_text("list name", name),
            ListField::Position(position) => validate_position("list position", position),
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
    ListSet {
        id: Uuid,
        field: ListField,
        updated_at: i64,
    },
    ListDelete(Uuid),

    // Item mutations.  All carry `list_id` so the server can route broadcasts
    // and gate auth without a database lookup, and so the audit log row always
    // has a non-NULL list_id even after the row is deleted.
    ItemAdd(Item),
    ItemSet {
        id: Uuid,
        list_id: Uuid,
        field: ItemField,
        updated_at: i64,
    },
    ItemDelete {
        id: Uuid,
        list_id: Uuid,
    },
}

impl Mutation {
    /// Apply mutation to in-memory list state (idempotent). An update only takes effect if it
    /// is strictly newer than the list, the same rule the server applies.
    pub fn apply_to_lists(&self, lists: &mut Vec<List>) {
        match self {
            Mutation::ListAdd(list) if !lists.iter().any(|l| l.id == list.id) => {
                // Idempotent: only add if absent.
                lists.push(list.clone());
                lists.sort_by(|a, b| a.position.cmp(&b.position));
            }
            Mutation::ListSet { id, field, updated_at } => {
                if let Some(list) = lists.iter_mut().find(|l| l.id == *id && l.updated_at < *updated_at) {
                    match field.clone() {
                        ListField::Name(name) => list.name = name,
                        ListField::Position(position) => list.position = position,
                    }
                    list.updated_at = *updated_at;
                    lists.sort_by(|a, b| a.position.cmp(&b.position));
                }
            }
            Mutation::ListDelete(id) => {
                lists.retain(|l| l.id != *id);
            }
            _ => {} // Item mutations don't affect lists
        }
    }

    /// Apply mutation to in-memory item state (idempotent). An update only takes effect if it
    /// is strictly newer than the last write to the same field, and updates and deletes only
    /// reach an item of the mutation's own list: the same rules the server applies.
    pub fn apply_to_items(&self, items: &mut Vec<Item>) {
        match self {
            Mutation::ItemAdd(item) if !items.iter().any(|i| i.id == item.id) => {
                // Idempotent: only add if absent.
                items.push(item.clone());
                items.sort_by(|a, b| a.position.cmp(&b.position));
            }
            Mutation::ItemSet {
                id,
                list_id,
                field,
                updated_at,
            } => {
                if let Some(item) = items.iter_mut().find(|i| i.id == *id && i.list_id == *list_id) {
                    item.set(field.clone(), *updated_at);
                    items.sort_by(|a, b| a.position.cmp(&b.position));
                }
            }
            Mutation::ItemDelete { id, list_id } => {
                items.retain(|i| i.id != *id || i.list_id != *list_id);
            }
            _ => {} // List mutations don't affect items
        }
    }

    /// Get the target ID of this mutation (either list or item)
    pub fn target_id(&self) -> Uuid {
        match self {
            Mutation::ListAdd(list) => list.id,
            Mutation::ListSet { id, .. } => *id,
            Mutation::ListDelete(id) => *id,
            Mutation::ItemAdd(item) => item.id,
            Mutation::ItemSet { id, .. } => *id,
            Mutation::ItemDelete { id, .. } => *id,
        }
    }

    /// Get the list_id this mutation targets.  Every variant carries it, so
    /// callers never need to consult the database to route a mutation.
    pub fn list_id(&self) -> Uuid {
        match self {
            Mutation::ListAdd(list) => list.id,
            Mutation::ListSet { id, .. } => *id,
            Mutation::ListDelete(id) => *id,
            Mutation::ItemAdd(item) => item.list_id,
            Mutation::ItemSet { list_id, .. } => *list_id,
            Mutation::ItemDelete { list_id, .. } => *list_id,
        }
    }

    /// Names the operation and the field it sets; two fields must not share a name, or
    /// [`Self::equals_for_dedup`] would drop one of them.
    pub fn mutation_type(&self) -> &'static str {
        match self {
            Mutation::ListAdd(_) => "ListAdd",
            Mutation::ListSet { field, .. } => match field {
                ListField::Name(_) => "ListSetName",
                ListField::Position(_) => "ListSetPosition",
            },
            Mutation::ListDelete(_) => "ListDelete",
            Mutation::ItemAdd(_) => "ItemAdd",
            Mutation::ItemSet { field, .. } => match field {
                ItemField::Title(_) => "ItemSetTitle",
                ItemField::Completed(_) => "ItemSetCompleted",
                ItemField::Position(_) => "ItemSetPosition",
                ItemField::Notes(_) => "ItemSetNotes",
            },
            Mutation::ItemDelete { .. } => "ItemDelete",
        }
    }

    /// Puts what a mutation needs before it, and keeps the order of mutations of the same kind: a list's
    /// older update loses if a newer one is applied first.
    pub fn sort_by_dependency(mutations: &mut [Mutation]) {
        mutations.sort_by_key(|m| match m {
            Mutation::ListAdd(_) => 0,
            Mutation::ListSet { .. } => 1,
            Mutation::ItemAdd(_) => 2,
            Mutation::ItemSet { .. } => 3,
            Mutation::ItemDelete { .. } => 4,
            Mutation::ListDelete(_) => 5,
        });
    }

    /// Whether both do the same thing to the same target, whatever values they carry: two titles
    /// for one item do, a title and its notes do not.
    pub fn equals_for_dedup(&self, other: &Mutation) -> bool {
        self.target_id() == other.target_id() && self.mutation_type() == other.mutation_type()
    }

    /// The timestamp an update carries for conflict resolution; `None` for adds and deletes.
    pub fn updated_at(&self) -> Option<i64> {
        match self {
            Mutation::ListSet { updated_at, .. } | Mutation::ItemSet { updated_at, .. } => Some(*updated_at),
            Mutation::ListAdd(_) | Mutation::ListDelete(_) | Mutation::ItemAdd(_) | Mutation::ItemDelete { .. } => None,
        }
    }

    /// Whether the server having applied `self` means the queued mutation `pending` no longer
    /// needs sending: it is the same operation on the same target, and not a newer edit.
    pub fn settles(&self, pending: &Mutation) -> bool {
        self.equals_for_dedup(pending) && pending.updated_at() <= self.updated_at()
    }
}

/// Merge local and server items using Last-Write-Wins (LWW) semantics.
///
/// - Items present **only on the server**: added to the result.
/// - Items present **only locally** (e.g. created offline): kept in the result.
/// - Items present on **both sides**: each field takes the later write
///   ([`Item::merge_newer_fields`]). Equal timestamps keep the local value.
///
/// The result is sorted ascending by `position`.
pub fn merge_items_lww(mut local: Vec<Item>, server: Vec<Item>) -> Vec<Item> {
    for server_item in server {
        if let Some(local_item) = local.iter_mut().find(|i| i.id == server_item.id) {
            local_item.merge_newer_fields(server_item);
        } else {
            local.push(server_item);
        }
    }
    local.sort_by(|a, b| a.position.cmp(&b.position));
    local
}

/// Merge local and server lists using Last-Write-Wins (LWW) semantics.
///
/// Like [`merge_items_lww`], but a list resolves as a whole on its `updated_at`.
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

/// The positions to save, in this order, to move the row at `old_idx` of `rows` to `new_idx`;
/// none if nothing moves.
///
/// `rows` must be exactly the items on screen, in order: the indices are those of the DOM, as
/// SortableJS reports them. `items` also holds those the filter hides, in the same order; the ones
/// of other lists are ignored.
///
/// Normally only the moved item gets a new position. But items can share one, when two devices added
/// or moved them at the same moment, and no key fits between equal ones: then those above or below
/// the gap, whichever are fewer, make room.
pub fn calculate_reorder_positions(
    items: &[Item],
    rows: &[Item],
    old_idx: usize,
    new_idx: usize,
) -> Vec<(Uuid, String)> {
    let Some(moved) = rows.get(old_idx).filter(|_| old_idx != new_idx) else {
        return Vec::new();
    };
    let mut other_rows = rows.iter().filter(|r| r.id != moved.id);
    let above = other_rows.clone().take(new_idx).last().map(|r| r.position.as_str());
    let next = other_rows.nth(new_idx);
    let below = next.map(|r| r.position.as_str());

    // No key fits between two rows at the same position, so the items there above or below the gap,
    // whichever are fewer, make room.
    let list = || items.iter().filter(|i| i.list_id == moved.list_id);
    let tied: Vec<Uuid> = list()
        .filter(|i| i.id != moved.id && above == below && below == Some(&i.position))
        .map(|i| i.id)
        .collect();
    let gap = tied.iter().take_while(|id| next.is_some_and(|n| n.id != **id)).count();
    let (tied_above, tied_below) = tied.split_at(gap);
    let upwards = if tied.is_empty() {
        next.is_some()
    } else {
        tied_above.len() < tied_below.len()
    };

    // `key` is what a device that sees the same list without this move gives an item it puts here, so
    // the moved item's old position counts.
    let mut positions = list().map(|i| i.position.as_str());
    let (lower, upper) = if upwards {
        (positions.rfind(|p| Some(*p) < below), below)
    } else {
        (above, positions.find(|p| Some(*p) > above))
    };
    let Ok(key) = fractional::key_between(lower, upper) else {
        return Vec::new();
    };
    if tied.is_empty() {
        return vec![(moved.id, key)];
    }

    // The tied ones stay nearer to their old position than `key`, or such an item would end up among
    // them; one key nearer still, in case the other device puts a second item here.
    // The moved item last, so that no other item passes another on a device that has only some of
    // the changes yet.
    if upwards {
        let keys = fractional::key_between(Some(&key), upper)
            .and_then(|limit| fractional::keys_between(Some(&limit), upper, tied_above.len() + 1))
            .unwrap_or_default();
        [tied_above, &[moved.id]].concat().into_iter().zip(keys).collect()
    } else {
        let keys = fractional::key_between(lower, Some(&key))
            .and_then(|limit| fractional::keys_between(lower, Some(&limit), tied_below.len() + 1))
            .unwrap_or_default();
        [&[moved.id], tied_below].concat().into_iter().zip(keys).rev().collect()
    }
}

/// Wire protocol message for WebSocket communication between frontend and backend.
///
/// Both sides must agree on the serialisation format.  Having a single definition
/// here guarantees that: any change to the protocol is a single-file edit that
/// produces compile errors on every call site in both crates.
///
/// ## Auth handshake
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
pub const PROTOCOL_VERSION: u32 = 3;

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
    /// Ends with an `ItemDelete` for each mutation in the request that was refused because its item was already deleted.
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

/// Maximum length of an item's notes, in chars. At four bytes each this is 40 KB, well inside
/// the server's sync body and WebSocket frame limits.
pub const MAX_NOTES_LEN: usize = 10_000;

/// Notes are multi-line: newlines and tabs are allowed, other control characters are not.
pub fn validate_notes(value: &str) -> Result<(), String> {
    let len = value.chars().count();
    if len > MAX_NOTES_LEN {
        return Err(format!("item notes are too long ({len} chars, max {MAX_NOTES_LEN})"));
    }
    if value.chars().any(|c| c.is_control() && c != '\t' && c != '\n') {
        return Err("item notes contain control characters".to_string());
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

/// In bytes. The app's own are UUIDs.
pub const MAX_DEVICE_ID_LEN: usize = 64;

/// The server stores the id with every change, so its size counts once per change, not per request.
pub fn validate_device_id(device_id: &str) -> Result<(), String> {
    if device_id.len() > MAX_DEVICE_ID_LEN {
        return Err(format!("device_id is longer than {MAX_DEVICE_ID_LEN} bytes"));
    }
    Ok(())
}

/// Turn typed or pasted text into notes that pass [`validate_notes`]: CRLF and lone CR become
/// newlines, other control characters are dropped, and the result is cut to [`MAX_NOTES_LEN`].
pub fn sanitize_notes(input: &str) -> String {
    input
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
        .take(MAX_NOTES_LEN)
        .collect()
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
            Mutation::ListSet { field, .. } => field.validate(),
            Mutation::ListDelete(_) => Ok(()),
            Mutation::ItemAdd(item) => item.clone().into_fields().iter().try_for_each(|(f, _)| f.validate()),
            Mutation::ItemSet { field, .. } => field.validate(),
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
                notes: String::new(),
                updated_at: 100,
                field_times: FieldTimes::all(100),
            }),
            Mutation::ItemSet {
                id: item1_id,
                list_id,
                field: ItemField::Completed(true),
                updated_at: 100,
            },
            // List deletion (should be last)
            Mutation::ListDelete(list_id),
            // Item updates (should be middle)
            Mutation::ItemSet {
                id: item2_id,
                list_id,
                field: ItemField::Title("Updated".to_string()),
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
                notes: String::new(),
                updated_at: 100,
                field_times: FieldTimes::all(100),
            }),
            // List updates (should be after list add, before items)
            Mutation::ListSet {
                id: list_id,
                field: ListField::Name("Updated List".to_string()),
                updated_at: 100,
            },
            Mutation::ListSet {
                id: list_id,
                field: ListField::Position(key(5.0)),
                updated_at: 100,
            },
            // Item deletion (should be before list deletion)
            Mutation::ItemDelete { id: item1_id, list_id },
        ];

        // Sort the mutations
        Mutation::sort_by_dependency(&mut mutations);

        // Verify correct order
        let types: Vec<_> = mutations.iter().map(|m| m.mutation_type()).collect();

        assert_eq!(types[0], "ListAdd", "ListAdd should be first");
        assert_eq!(types[1], "ListSetName", "list updates should follow list adds");
        assert_eq!(types[2], "ListSetPosition", "updates should keep their order");

        // ItemAdd mutations (order among same priority is preserved)
        assert!(
            types[3] == "ItemAdd" && types[4] == "ItemAdd",
            "ItemAdd mutations should come after list operations"
        );

        assert_eq!(types[5], "ItemSetCompleted", "item updates should follow item adds");
        assert_eq!(types[6], "ItemSetTitle", "updates should keep their order");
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
                notes: String::new(),
                updated_at: 100,
                field_times: FieldTimes::all(100),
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
                notes: String::new(),
                updated_at: 100,
                field_times: FieldTimes::all(100),
            }),
            Mutation::ItemAdd(Item {
                id: item2_id,
                list_id,
                title: "Item 2".to_string(),
                completed: false,
                position: key(2.0),
                notes: String::new(),
                updated_at: 100,
                field_times: FieldTimes::all(100),
            }),
            Mutation::ItemAdd(Item {
                id: item3_id,
                list_id,
                title: "Item 3".to_string(),
                completed: false,
                position: key(3.0),
                notes: String::new(),
                updated_at: 100,
                field_times: FieldTimes::all(100),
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
            notes: String::new(),
            updated_at: 100,
            field_times: FieldTimes::all(100),
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Item".to_string(), // Same item, even with same data
            completed: false,
            position: key(1.0),
            notes: String::new(),
            updated_at: 100,
            field_times: FieldTimes::all(100),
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
            notes: String::new(),
            updated_at: 100,
            field_times: FieldTimes::all(100),
        });

        let mutation2 = Mutation::ItemAdd(Item {
            id: item2_id,
            list_id,
            title: "Item 2".to_string(),
            completed: false,
            position: key(2.0),
            notes: String::new(),
            updated_at: 100,
            field_times: FieldTimes::all(100),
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

        let mutation1 = Mutation::ItemSet {
            id: item_id,
            list_id,
            field: ItemField::Title("Title 1".to_string()),
            updated_at: 100,
        };

        let mutation2 = Mutation::ItemSet {
            id: item_id,
            list_id,
            field: ItemField::Title("Title 2".to_string()),
            updated_at: 200,
        };

        assert!(
            mutation1.equals_for_dedup(&mutation2),
            "Two title changes of the same item should be equal (dedup logic)"
        );
    }

    #[test]
    fn test_mutations_equal_different_mutation_types() {
        let item_id = Uuid::now_v7();
        let list_id = Uuid::now_v7();

        let mutation1 = Mutation::ItemSet {
            id: item_id,
            list_id,
            field: ItemField::Title("Title".to_string()),
            updated_at: 100,
        };

        let mutation2 = Mutation::ItemSet {
            id: item_id,
            list_id,
            field: ItemField::Completed(true),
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

        let mutation1 = Mutation::ListSet {
            id: list_id,
            field: ListField::Name("Name 1".to_string()),
            updated_at: 100,
        };

        let mutation2 = Mutation::ListSet {
            id: list_id,
            field: ListField::Name("Name 2".to_string()),
            updated_at: 200,
        };

        assert!(
            mutation1.equals_for_dedup(&mutation2),
            "ListSet mutations of the name for same list should be equal"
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
            notes: String::new(),
            updated_at: 1_000,
            field_times: FieldTimes::all(1_000),
        }];

        Mutation::ItemSet {
            id: item_id,
            list_id,
            field: ItemField::Title("New".to_string()),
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
            notes: String::new(),
            updated_at: 1_000,
            field_times: FieldTimes::all(1_000),
        }];

        Mutation::ItemSet {
            id: item_id,
            list_id,
            field: ItemField::Completed(true),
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
            notes: String::new(),
            updated_at: 1_000,
            field_times: FieldTimes::all(1_000),
        }];

        Mutation::ItemSet {
            id: item_id,
            list_id,
            field: ItemField::Position(key(5.0)),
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

        Mutation::ListSet {
            id: list_id,
            field: ListField::Name("New Name".to_string()),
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

        Mutation::ListSet {
            id: list_id,
            field: ListField::Position(key(99.0)),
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

    // ── calculate_reorder_positions ───────────────────────────────────────────

    fn make_item(id: Uuid, list_id: Uuid, position: f64) -> Item {
        let position_key = key(position);
        Item {
            id,
            list_id,
            title: format!("item-{position}"),
            completed: false,
            position: position_key,
            notes: String::new(),
            updated_at: 0,
            field_times: FieldTimes::all(0),
        }
    }

    /// A move in a list where every position is different, and nothing is hidden.
    fn move_one(items: &[Item], old_idx: usize, new_idx: usize) -> Option<(Uuid, String)> {
        let mut changes = calculate_reorder_positions(items, items, old_idx, new_idx);
        assert!(changes.len() <= 1, "only the moved item changes: {changes:?}");
        changes.pop()
    }

    #[test]
    fn test_reorder_same_index_is_noop() {
        let list_id = Uuid::now_v7();
        let items = vec![
            make_item(Uuid::now_v7(), list_id, 1.0),
            make_item(Uuid::now_v7(), list_id, 2.0),
        ];
        assert!(
            move_one(&items, 0, 0).is_none(),
            "Moving to same index should return None"
        );
        assert!(
            move_one(&items, 1, 1).is_none(),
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
            move_one(&items, 99, 0).is_none(),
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
        let (moved_id, pos) = move_one(&items, 2, 0).expect("Should return a result");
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
        let (moved_id, pos) = move_one(&items, 0, 2).expect("Should return a result");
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
        let (moved_id, pos) = move_one(&items, 2, 1).expect("Should return a result");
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
        let (moved_id, pos) = move_one(&items, 0, 1).expect("Should return a result");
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
        let (moved_id, pos) = move_one(&items, 2, 1).expect("Should return a result");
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
                let (id, pos) = move_one(&items, old, new).unwrap();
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

        let (moved_id, _) = move_one(&all_items, 0, 1).expect("Should return a result");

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
    /// calculate_reorder_positions returns the correct item.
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

        // Fix: filter to current list before passing to calculate_reorder_positions.
        let mut list_b_items: Vec<Item> = all_items.into_iter().filter(|i| i.list_id == list_b_id).collect();
        list_b_items.sort_by(|a, b| a.position.cmp(&b.position));

        let (moved_id, pos) = move_one(&list_b_items, 0, 1).expect("Should return a result");

        // Fix: returns the correct item from list B.
        assert_eq!(moved_id, b1_id, "Should move b1 (the item the user dragged)");
        // b1 moved to after b2 (the only other item), so pos > b2.position = 2.0
        assert!(pos > key(2.0), "{pos}");
    }

    /// Items titled by their letter, with ids in the order given.
    fn lettered(items: &[(&str, &str)]) -> Vec<Item> {
        let item = |(n, (title, position)): (usize, &(&str, &str))| Item {
            id: Uuid::from_u128(n as u128 + 1),
            ..Item::new_with_timestamp(Uuid::nil(), *title, *position, 0)
        };
        items.iter().enumerate().map(item).collect()
    }

    fn move_to_position(items: &mut [Item], (id, position): &(Uuid, String), at: i64) {
        let item = items.iter_mut().find(|i| i.id == *id).unwrap();
        item.set(ItemField::Position(position.clone()), at);
    }

    /// The titles in the order every device shows them.
    fn order(items: &[Item]) -> String {
        let mut items: Vec<&Item> = items.iter().collect();
        items.sort_by_key(|i| (&i.position, i.id));
        items.iter().map(|i| i.title.as_str()).collect()
    }

    fn without(titles: &str, title: &str) -> String {
        titles.replace(title, "")
    }

    #[test]
    fn a_move_past_or_between_equal_positions_is_saved_whatever_is_hidden() {
        for positions in [
            ["a0", "a1", "a1", "a2", "a3"],
            ["a0", "a1", "a1", "a1", "a2"],
            ["a1", "a1", "a2", "a2", "a2"],
            ["a1", "a1", "a1", "a1", "a1"],
        ] {
            let titles = ["A", "B", "C", "D", "E"];
            let items = lettered(&std::array::from_fn::<_, 5, _>(|i| (titles[i], positions[i])));
            for shown in 0..32 {
                let rows: Vec<Item> = (0..5)
                    .filter(|i| shown & (1 << i) != 0)
                    .map(|i| items[i].clone())
                    .collect();
                for (old, new) in (0..rows.len()).flat_map(|old| (0..rows.len()).map(move |new| (old, new))) {
                    let case = format!("{positions:?}, showing {}, {old} -> {new}", order(&rows));
                    let changes = calculate_reorder_positions(&items, &rows, old, new);
                    assert_eq!(changes.is_empty(), old == new, "{case}");

                    let moved = &rows[old].title;
                    let mut after = items.clone();
                    for (n, change) in changes.iter().enumerate() {
                        let is_last = n + 1 == changes.len();
                        assert_eq!(change.0 == rows[old].id, is_last, "{case}: the moved item comes last");
                        move_to_position(&mut after, change, 1);
                        assert_eq!(
                            without(&order(&after), moved),
                            without("ABCDE", moved),
                            "{case}: the others stay"
                        );
                    }

                    let mut wanted: Vec<&str> = rows.iter().map(|i| i.title.as_str()).collect();
                    let title = wanted.remove(old);
                    wanted.insert(new, title);
                    after.retain(|i| rows.iter().any(|r| r.id == i.id));
                    assert_eq!(order(&after), wanted.concat(), "{case}");
                }
            }
        }
    }

    #[test]
    fn a_move_between_equal_positions_changes_the_side_with_fewer_items() {
        let items = lettered(&[("A", "a0"), ("B", "a1"), ("C", "a1"), ("D", "a1"), ("E", "a2")]);
        let changed = |old, new| -> String {
            let changes = calculate_reorder_positions(&items, &items, old, new);
            let title = |id| items.iter().find(|i| i.id == id).unwrap().title.as_str();
            changes.iter().map(|(id, _)| title(*id)).collect()
        };
        assert_eq!(changed(4, 2), "BE", "only B above");
        assert_eq!(changed(4, 3), "DE", "only D below");
        assert_eq!(changed(4, 1), "E", "above all of them");
    }

    #[test]
    fn a_move_never_takes_the_position_of_a_hidden_item() {
        let items = lettered(&[("A", "a0"), ("B", "a1"), ("C", "a2"), ("D", "a3")]);
        let rows: Vec<Item> = items.iter().filter(|i| i.title != "B").cloned().collect();
        for (old, new) in [(2, 1), (2, 0), (0, 1), (0, 2)] {
            let changes = calculate_reorder_positions(&items, &rows, old, new);
            assert_eq!(changes.len(), 1);
            assert!(items.iter().all(|i| i.position != changes[0].1), "{old} -> {new}");
        }
    }

    #[test]
    fn a_move_lands_directly_above_the_next_row_whatever_other_lists_hold() {
        let mut items = lettered(&[("A", "a0"), ("B", "a1"), ("-", "a1V"), ("C", "a2"), ("D", "a3")]);
        items[2].list_id = Uuid::from_u128(1);
        let rows = [items[0].clone(), items[3].clone(), items[4].clone()];
        assert_eq!(
            calculate_reorder_positions(&items, &rows, 2, 1),
            [(items[4].id, "a1V".to_string())]
        );
    }

    #[test]
    fn a_move_beside_a_hidden_item_at_the_same_position_changes_only_the_moved_item() {
        let items = lettered(&[
            ("A", "a0"),
            ("B", "a0"),
            ("C", "a1"),
            ("D", "a2"),
            ("E", "a2"),
            ("F", "a2"),
            ("G", "a3"),
        ]);
        let rows: Vec<Item> = items.iter().filter(|i| "BCE".contains(&i.title)).cloned().collect();
        for (old, new, result) in [
            (0, 1, "ACBDEFG"),
            (0, 2, "ACDEFBG"),
            (1, 0, "CABDEFG"),
            (1, 2, "ABDEFCG"),
            (2, 0, "EABCDFG"),
            (2, 1, "ABECDFG"),
        ] {
            let changes = calculate_reorder_positions(&items, &rows, old, new);
            assert_eq!(changes.len(), 1, "{old} -> {new}: {changes:?}");
            let mut after = items.clone();
            move_to_position(&mut after, &changes[0], 1);
            assert_eq!(order(&after), result, "{old} -> {new}");
        }
    }

    #[test]
    fn what_another_device_puts_beside_equal_positions_stays_there() {
        let items = lettered(&[
            ("A", "a0"),
            ("B", "a1"),
            ("C", "a2"),
            ("D", "a2"),
            ("E", "a2"),
            ("F", "a3"),
        ]);
        let changes = |moves: &[(usize, usize)]| {
            let mut seen = items.clone();
            let mut changes = Vec::new();
            for &(old, new) in moves {
                for change in calculate_reorder_positions(&seen, &seen, old, new) {
                    move_to_position(&mut seen, &change, 1);
                    changes.push(change);
                }
                seen.sort_by_key(|i| (i.position.clone(), i.id));
            }
            changes
        };
        for (here, there, result) in [
            ((5, 4), &[(0, 4)][..], "BCDFEA"),     // F between D and E, which moves E; A below E
            ((5, 4), &[(0, 4), (0, 3)], "CDFEBA"), // and B between E and A
            ((1, 2), &[(5, 2)], "AFCBDE"),         // B between C and D, which moves C; F above C
            ((1, 2), &[(5, 2), (0, 2)], "FACBDE"), // and A between F and C
        ] {
            let mut after = items.clone();
            for change in changes(&[here]).iter().chain(&changes(there)) {
                move_to_position(&mut after, change, 1);
            }
            assert_eq!(order(&after), result, "{here:?}, {there:?}");
        }
    }

    #[test]
    fn an_item_added_beside_equal_positions_stays_last() {
        let items = lettered(&[("A", "a0"), ("B", "a1"), ("C", "a1")]);
        let mut after = items.clone();
        for change in calculate_reorder_positions(&items, &items, 0, 1) {
            move_to_position(&mut after, &change, 1);
        }
        let position = next_item_position(&items, Uuid::nil());
        after.push(Item::new_with_timestamp(Uuid::nil(), "+", position, 1));
        assert_eq!(order(&after), "BAC+");
    }

    #[test]
    fn two_devices_dropping_between_the_same_equal_positions_both_succeed() {
        let items = lettered(&[("A", "a0"), ("X", "a1"), ("Y", "a1"), ("B", "a2"), ("C", "a3")]);
        let drop = |title: &str| {
            let old = items.iter().position(|i| i.title == title).unwrap();
            calculate_reorder_positions(&items, &items, old, if old == 0 { 1 } else { 2 })
        };
        for (one, other) in [("A", "B"), ("A", "C"), ("B", "C")] {
            for (one, other) in [(one, other), (other, one)] {
                let mut after = items.clone();
                for (title, at) in [(one, 10), (other, 20)] {
                    for (change, n) in drop(title).iter().zip(0..) {
                        move_to_position(&mut after, change, at + n);
                    }
                }
                let result = order(&after);
                let between = &result[result.find('X').unwrap()..result.find('Y').unwrap()];
                assert!(
                    between.contains(one) && between.contains(other),
                    "{one}, then {other}: {result}"
                );
            }
        }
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
            notes: String::new(),
            updated_at,
            field_times: FieldTimes::all(updated_at),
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

    // ── Per-field last-write-wins ─────────────────────────────────────────────

    fn title_update(item: &Item, title: &str, updated_at: i64) -> Mutation {
        Mutation::ItemSet {
            id: item.id,
            list_id: item.list_id,
            field: ItemField::Title(title.to_string()),
            updated_at,
        }
    }

    fn notes_update(item: &Item, notes: &str, updated_at: i64) -> Mutation {
        Mutation::ItemSet {
            id: item.id,
            list_id: item.list_id,
            field: ItemField::Notes(notes.to_string()),
            updated_at,
        }
    }

    fn completion(item: &Item, completed: bool, updated_at: i64) -> Mutation {
        Mutation::ItemSet {
            id: item.id,
            list_id: item.list_id,
            field: ItemField::Completed(completed),
            updated_at,
        }
    }

    fn move_to(item: &Item, position: String, updated_at: i64) -> Mutation {
        Mutation::ItemSet {
            id: item.id,
            list_id: item.list_id,
            field: ItemField::Position(position),
            updated_at,
        }
    }

    #[test]
    fn test_updates_to_different_fields_survive_in_any_order() {
        let base = Item::new_with_timestamp(Uuid::now_v7(), "Milk", key(1.0), 100);
        let edits = [
            title_update(&base, "Oat milk", 110),
            completion(&base, true, 140),
            notes_update(&base, "2 litres", 120),
            move_to(&base, key(3.0), 130),
        ];
        let mut forwards = vec![base.clone()];
        edits.iter().for_each(|m| m.apply_to_items(&mut forwards));
        let mut backwards = vec![base];
        edits.iter().rev().for_each(|m| m.apply_to_items(&mut backwards));

        assert_eq!(forwards, backwards);
        let item = &forwards[0];
        assert_eq!((item.title.as_str(), item.completed), ("Oat milk", true));
        assert_eq!((item.notes.as_str(), &item.position), ("2 litres", &key(3.0)));
        assert_eq!(item.updated_at, 140, "the latest field write");
    }

    #[test]
    fn test_a_stale_or_tied_update_never_replaces_its_field() {
        let base = Item::new_with_timestamp(Uuid::now_v7(), "Milk", key(1.0), 100);
        for at in [99, 100] {
            let mut items = vec![base.clone()];
            title_update(&base, "x", at).apply_to_items(&mut items);
            notes_update(&base, "x", at).apply_to_items(&mut items);
            completion(&base, true, at).apply_to_items(&mut items);
            move_to(&base, key(3.0), at).apply_to_items(&mut items);
            assert_eq!(items, vec![base.clone()], "updated_at {at}");
        }
    }

    #[test]
    fn test_a_stale_or_tied_list_update_is_ignored() {
        let list = make_merge_list(Uuid::now_v7(), "Groceries", 100, 1.0);
        for at in [99, 100] {
            let mut lists = vec![list.clone()];
            Mutation::ListSet {
                id: list.id,
                field: ListField::Name("x".into()),
                updated_at: at,
            }
            .apply_to_lists(&mut lists);
            Mutation::ListSet {
                id: list.id,
                field: ListField::Position(key(3.0)),
                updated_at: at,
            }
            .apply_to_lists(&mut lists);
            assert_eq!(lists, vec![list.clone()], "updated_at {at}");
        }
    }

    #[test]
    fn test_snapshot_merge_resolves_each_field_like_the_mutations_would() {
        let base = Item::new_with_timestamp(Uuid::now_v7(), "Milk", key(1.0), 100);
        let mine = [notes_update(&base, "mine", 130), title_update(&base, "mine", 110)];
        let theirs = [completion(&base, true, 120), title_update(&base, "theirs", 115)];

        let mut local = vec![base.clone()];
        mine.iter().for_each(|m| m.apply_to_items(&mut local));
        let mut server = vec![base.clone()];
        theirs.iter().for_each(|m| m.apply_to_items(&mut server));
        let merged = merge_items_lww(local, server);

        let mut replayed = vec![base];
        mine.iter().chain(&theirs).for_each(|m| m.apply_to_items(&mut replayed));
        assert_eq!(merged, replayed);
        assert_eq!((merged[0].title.as_str(), merged[0].notes.as_str()), ("theirs", "mine"));
        assert!(merged[0].completed);
        assert_eq!(merged[0].updated_at, 130);
    }

    #[test]
    fn test_an_echo_settles_only_pending_edits_it_covers() {
        let item = Item::new_with_timestamp(Uuid::now_v7(), "Milk", key(1.0), 100);
        let older = notes_update(&item, "a", 200);
        let newer = notes_update(&item, "ab", 201);
        assert!(older.settles(&older));
        assert!(newer.settles(&older), "a newer write beats the queued one");
        assert!(
            !older.settles(&newer),
            "the queued edit is newer and must still be sent"
        );
        assert!(!newer.settles(&title_update(&item, "x", 1)));
        let delete = Mutation::ItemDelete {
            id: item.id,
            list_id: item.list_id,
        };
        assert!(delete.settles(&delete));
    }

    #[test]
    fn test_items_stored_before_notes_existed_still_load() {
        let old = format!(
            r#"{{"id":"{}","list_id":"{}","title":"Milk","completed":true,"position":"a0","updated_at":42}}"#,
            Uuid::now_v7(),
            Uuid::now_v7()
        );
        let item: Item = serde_json::from_str(&old).unwrap();
        assert_eq!(item.notes, "");
        assert_eq!(item.updated_at, 42);
        assert_eq!(item.field_times, FieldTimes::all(42));
        let round_tripped: Item = serde_json::from_str(&serde_json::to_string(&item).unwrap()).unwrap();
        assert_eq!(round_tripped, item);
    }

    #[test]
    fn test_notes_allow_newlines_and_tabs_only() {
        assert!(validate_notes("").is_ok());
        assert!(validate_notes("one\n\ttwo").is_ok());
        assert!(validate_notes(&"\u{1F95B}".repeat(MAX_NOTES_LEN)).is_ok());
        assert!(validate_notes(&"x".repeat(MAX_NOTES_LEN + 1)).is_err());
        for bad in ["a\rb", "a\0b", "a\u{7f}b", "a\u{85}b"] {
            assert!(validate_notes(bad).is_err(), "{bad:?}");
        }
        let item = Item {
            notes: "a\0b".into(),
            ..Item::new_with_timestamp(Uuid::now_v7(), "Milk", key(1.0), 1)
        };
        assert!(notes_update(&item, "a\0b", 2).validate().is_err());
        assert!(Mutation::ItemAdd(item).validate().is_err());
    }

    #[test]
    fn test_sanitize_notes_normalises_pasted_text() {
        assert_eq!(sanitize_notes("a\r\nb\rc\n\td\0\u{7}"), "a\nb\nc\n\td");
        let long = sanitize_notes(&"é\r\n".repeat(MAX_NOTES_LEN));
        assert_eq!(long.chars().count(), MAX_NOTES_LEN);
        assert!(validate_notes(&long).is_ok());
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
            Mutation::ItemSet {
                id: ok_item.id,
                list_id,
                field: ItemField::Position("a00".to_string()),
                updated_at: 2,
            }
            .validate()
            .is_err()
        );
        assert!(
            Mutation::ListSet {
                id: list_id,
                field: ListField::Name("a\u{0007}".to_string()),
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
        assert_eq!(next_updated_at(i64::MAX), i64::MAX);
    }
}
