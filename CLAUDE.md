# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

> **Ground truth policy.** This file was re-verified against the code on 2026-09-12
> (items, notes and conflict handling: 2026-12-25).
> Earlier revisions claimed that capability tokens were "built but not enforced" and
> that CORS config was ignored; both were false by then. If anything here disagrees
> with the code, the code wins — fix the document, do not "fix" the code to match it.
> Security posture and open risks live in [AUDIT.md](./AUDIT.md) and
> [SECURITY.md](./SECURITY.md).

## Build Commands

### Frontend (Leptos WebAssembly)

```bash
# Prerequisites (one-time setup)
cargo install trunk
rustup target add wasm32-unknown-unknown

# Development with live reload
cd crates/frontend
trunk serve  # Starts dev server on http://localhost:8080

# Production build
cd crates/frontend
trunk build --release  # Output: dist/

# Build with custom API URL
cd crates/frontend
API_URL=https://api.example.com trunk build --release
```

### Backend (Axum server)

```bash
# Development
cargo run -p backend  # Loads .env automatically

# Production build
cargo build --release -p backend
./target/release/backend

# Configuration via environment variables
BIND_ADDRESS=0.0.0.0:3000 \
DATABASE_URL=sqlite:grocery.db \
CORS_ORIGINS=http://localhost:8080 \
BOOTSTRAP_AUTH=on \
cargo run -p backend
```

### Workspace Commands

```bash
# Check all crates
cargo check --workspace

# Run tests
cargo test --workspace

# Lint (matches CI exactly — -D warnings turns warnings into errors)
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Format check (matches CI)
cargo fmt --all -- --check

# Frontend test target for wasm32 (the native `cargo test` never compiles these)
cargo check -p frontend --all-targets --target wasm32-unknown-unknown

# Browser end-to-end tests (needs `cargo build -p backend` first, Node 26, `npx playwright install`)
cd e2e && npx playwright test

# Clean build artifacts
cargo clean
```

## Architecture Overview

This is a **local-first, real-time sync application** using Rust/Leptos with a mutation-based architecture supporting **multi-list management**.

### Three-Tier Structure

```
Frontend (WASM)          Shared Types           Backend (Axum)
- Leptos UI             - Item, List           - SQLite database
- IndexedDB             - Mutation (unified)   - WebSocket broadcast
- WebSocket client      - Helper functions     - REST API (token-scoped)
- SortableJS reorder    - Serde types          - Mutation logging
- Service worker        - Permission           - Capability tokens (enforced)
```

### Data Flow: Unified Mutation System

All state changes are expressed as **idempotent mutations** (`Mutation` enum in `shared/src/lib.rs`):

```rust
pub enum Mutation {
    // List mutations
    ListAdd(List),
    ListUpdateName { id, name },
    ListUpdatePosition { id, position },
    ListDelete(Uuid),

    // Item mutations
    ItemAdd(Item),
    ItemUpdateTitle { id, title },
    ItemSetComplete { id, completed },
    ItemUpdatePosition { id, position },
    ItemUpdateNotes { id, notes },
    ItemDelete(Uuid),
}
```

**Key properties:**
- **Unified system**: Single mutation type for both lists and items
- **Idempotent**: Safe to apply multiple times. Updates carry `updated_at` and are applied
  by both client (`Mutation::apply_to_items` / `apply_to_lists`) and server
  (`apply_mutation`'s `WHERE <field>_updated_at < ?`) only when strictly newer than the last
  write to that field. Title, completion, notes and position each have their own time
  (`Item::field_times`; `Item::updated_at` is the latest of them); lists use one `updated_at`
- **Deletion is final**: the server refuses any mutation of an item already deleted from that list,
  however late it arrives (`deleted_items`), and clients ignore messages that still carry the item
  (`DeletedItems` in `store.rs`)
- **Dependency-aware**: `Mutation::sort_by_dependency()` ensures lists sync before items
- **Offline-capable**: Queue mutations locally, sync when online
- **Shared helpers**: `equals_for_dedup()`, `settles()`, `target_id()`, `list_id()`, `mutation_type()` in shared crate

### Sync Strategy: Dual-Channel

**Primary: WebSocket** (real-time, bidirectional)
- Client connects to `ws://backend/api/ws`, then immediately sends
  `WsMessage::Auth { tokens }` with every capability token it holds
- Server verifies the tokens within a 5 s window, replies `AuthAck { subscribed_lists }`,
  and closes the socket if no `Auth` arrives in time
- Server forwards only mutations for lists in the client's authorized set, and
  ignores inbound mutations for lists outside it
- Sends mutations immediately when user makes changes
- Receives mutations from other clients via broadcast
- Auto-reconnects with exponential backoff (1s→30s cap), resets on success;
  reconnects deliberately whenever a new token is minted or imported so the
  next handshake covers it

**Fallback: HTTP** (periodic polling)
- POST `/api/sync` with `Authorization: Bearer <that list's token>`, the list's pending
  mutations and its cursor (`since`)
- One request is scoped to exactly one list: `ItemStore::sync_round` groups the pending
  queue by `list_id()` and makes one request per list. The server rejects a batch with
  403 if any mutation targets a different list
- A local list with no token is first registered (`POST /api/lists`, unauthenticated,
  idempotent) with a write token this device generates (`ItemStore::ensure_token`) before its
  first sync. The token is kept in `localStorage` (`list_claim:v1:<list id>`) until a later startup
  finds it in IndexedDB, so a lost response or an unfinished write is retried with the
  same token
- **Cursors, not timestamps.** Every applied mutation gets a per-list sequence number
  (`mutations.list_seq`). The response carries `cursor` (the highest seq covered) and the
  client stores it per list (`localStorage` key `sync_cursors:v2`) and sends it back as
  `since`. `since: null` (first contact with a list) returns a **snapshot** of the list's
  current state instead of history, so bootstrap cost is O(state). A `since` below the
  list's `compaction_floor` also returns a snapshot with `reset: true`
- WebSocket frames (`WsMessage::Mutated`) carry the same `seq`; the client advances its
  cursor on `seq == cursor + 1` and treats anything else as a gap that triggers an HTTP
  catch-up round
- **Protocol version.** `shared::PROTOCOL_VERSION` is sent by the client in `SyncRequest`
  and `WsMessage::Auth` and returned by the server in `SyncResponse`, `AuthAck` and
  `GET /api/versions`. Bump it on any wire-shape change. A client that sees a newer
  server refreshes its service worker and reloads once, then shows the update banner
  (`ItemStore::observe_server_protocol`, `UpdateBanner`); a server that sees a newer
  client answers `PROTOCOL_UNSUPPORTED`, which the client treats as retriable. The
  service worker is cache-first, so without this a deploy would strand every open tab
- Runs every 5 seconds via periodic task; also fired immediately on WS reconnect,
  on `online` events, and on `ResyncRequired`
- Also used for initial full sync on startup

**Decision logic** (in `ItemStore::apply_unified_mutation`):
```
queue to pending_mutations                      # always — the WS echo removes it
if ws.is_subscribed(mutation.list_id()):        # AuthAck covered this list
    also send via WebSocket → instant broadcast to other clients
else:
    HTTP sync round flushes it in ≤5 seconds (or immediately on reconnect/online)
```
Sync rounds are serialised (`sync_in_flight`) and do not start until IndexedDB has
been read (`storage_ready`), so a page load never re-bootstraps lists whose tokens are
still being loaded.

### State Management: ItemStore

`frontend/src/store.rs` — The **single source of truth** coordinating:

1. **In-memory state**: `RwSignal<Vec<Item>>` and `RwSignal<Vec<List>>` (Leptos reactive)
2. **IndexedDB**: Persistent local storage (survives browser reload)
3. **WebSocket**: Real-time sync channel
4. **HTTP sync**: Fallback and periodic sync
5. **Pending mutations**: Queue for offline changes (with automatic dependency ordering)

When user makes change → `apply_unified_mutation()`:
```rust
pub fn apply_unified_mutation(&self, mutation: Mutation) {
    // 1. Update in-memory state (UI auto-updates)
    self.lists.update(|lists| mutation.apply_to_lists(lists));
    self.items.update(|items| mutation.apply_to_items(items));

    // 2. Persist to IndexedDB (async, non-blocking)
    // Items go to the `store` object store, lists to `lists`; both are
    // persisted per-mutation (add/update/delete).

    // 3. Queue for sync (ALWAYS - ensures offline mutations persist)
    self.pending_mutations.update(|pending| {
        pending.retain(|m| !m.equals_for_dedup(&mutation));
        pending.push(mutation.clone());
    });

    // 4. Send to server immediately if WebSocket connected
    if self.ws.is_connected() {
        self.ws.send_mutation(mutation);
    }
}
```

**Important**: `create_list()` and `delete_list()` route through `apply_unified_mutation()`.
`create_list()` then triggers a sync round, which registers the list with the server
(`POST /api/lists`, the one unauthenticated write) together with its first token via
`ensure_token()` before the `ListAdd` is synced. Every user-entered string is passed
through `sanitize_text()` and every mutation through `Mutation::validate()` before it is
queued, mirroring the server's rules.

### Items, Notes and Undo

`components/item_view.rs`: a row is a checkbox plus a summary **button** that expands the item
in place (`open` in `item_list_view.rs`; local UI state, never synced). Expanded items stay
visible whatever the filter, so a remote tick cannot remove an editor in use.

- Typed text is a `Draft` until saved. A field with a draft ignores incoming updates. Drafts
  are saved on blur, collapse, unmount (`on_cleanup`: navigation, filter change) and when the
  page is hidden (`on_page_hidden`). An emptied summary reverts; it never deletes
- `delete_item_with_undo` hides the item (`ItemStore::items()` filters it out) and **delays**
  the `ItemDelete` for `UNDO_WINDOW_MS`; `undo_toast.rs` offers Undo. Do not implement undo by
  re-adding the item: a deleted id is refused. Hiding the page or starting another deletion lets
  the waiting one go through, and `sessionStorage` `deferred_delete:v1` finishes one interrupted
  by a crash
- Notes allow newlines and tabs, up to `shared::MAX_NOTES_LEN` chars (`validate_notes`,
  `sanitize_notes`)

### Database Layers

**Frontend: IndexedDB** (`frontend/src/db_service.rs`)
- Actor-like message passing architecture
- Background task processes requests via `unbounded_channel`
- Four object stores:
  - `store`: Item objects with `id` as key path
  - `lists`: List objects with `id` as key path
  - `pending_mutations`: Queued mutations for offline support
  - `tokens`: Capability tokens, one record per list with `list_id` as key path
- Bumping `DB_VERSION` clears every store, tokens included, and `localStorage`. Without its
  tokens a device cannot open its lists again. Adding a field does not need a bump: `Item` is deserialised through
  `StoredItem`, which fills in `notes` and `field_times` for items stored before they existed
- Sync cursors live in `localStorage` (`sync_cursors:v2`), as does a synchronous journal of
  the pending queue (`pending_mutations_journal:v1`) that survives a reload racing an
  IndexedDB write
- Every open tab shares this storage and only knows its own lists and edits, so write single
  records or changes (`change_pending`), never a whole collection from memory

**Backend: SQLite** (`backend/src/db.rs`)
- Tables (`Database::migrate` creates or upgrades them on every start):
  - `lists`: List state (id, name, position, is_default, timestamps)
  - `items`: Item state (id, list_id FK, title, completed, position, notes, timestamps, one
    `*_updated_at` per field; `add_notes_and_field_times` migrates older databases)
  - `mutations`: Unified audit log (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number)
  - `deleted_lists`: Tombstones to prevent resurrection
  - `deleted_items`: The same for items, per list; not pruned with the log, dropped with the list.
    A refused mutation gets no sequence number and no broadcast. `/api/sync` answers it with an
    `ItemDelete`, since the client's cursor may already be past the logged one
  - `share_tokens`: Capability token storage (hashed)
- FK enforcement: `Database::new()` sets `.foreign_keys(true)` via `SqliteConnectOptions` (explicit since Phase 1.5)
- Mutation log rows carry `list_seq` (per-list, contiguous); `lists.compaction_floor` is the
  oldest seq a client may resume from
- **Compaction** (`Database::compact`, every `COMPACTION_INTERVAL_SECS`, default hourly):
  superseded updates for the same target older than 10 minutes are dropped keeping the
  one that wins (latest `updated_at`, not latest logged); operations on deleted items/lists older than 10 minutes are dropped keeping the
  tombstone; rows older than `MUTATION_RETENTION_DAYS` (default 30) are dropped and the
  floor raised. Only the last step can force a client reset

### Capability Token System

`backend/src/capability.rs` — Token-based access control, **enforced on every data endpoint**.

- A token is 128 random bits, base64url-encoded; only its SHA-256 hash is stored
  (`share_tokens` table, with `permission`, optional `expires_at`, `revoked_at`)
- A token grants `read` or `write` on **exactly one list**
- `ExtractToken` (an Axum extractor) reads `Authorization: Bearer <token>` (never the URL)
  and yields a verified `TokenInfo`. Every error is a JSON
  body `{ "errcode", "error" }`: `TOKEN_UNKNOWN` / `TOKEN_REVOKED` / `TOKEN_EXPIRED` /
  `INSUFFICIENT_PERMISSION` (403) and `LIST_DELETED` (410). Tokens are **not** deleted
  with their list, so a device that was offline during a deletion learns "gone" rather
  than "forbidden" and drops the list (`ItemStore::forget_list`); a refused token
  makes the client use the list's next best one, and when none is left the client keeps
  the local copy, read-only, and stops syncing it. `TOKEN_UNKNOWN` is not a refusal unless the
  server knows another of the list's tokens: it may be running with the wrong database, so the
  list stays editable, its edits stay queued, and full sync rounds try again
- Enforced on: `GET/POST /api/items`, `POST/DELETE /api/items/{id}`, `GET /api/lists`,
  `POST /api/sync` (writes additionally call `require_write`). `POST /api/sync` compares
  every mutation's `list_id()` against the token's list; a read token may call it to pull,
  and any mutation in the request makes it a write. `apply_mutation` matches items on `list_id`
  as well as `id`, since handlers only authorize the `list_id` the mutation claims
- WebSocket: `ws_auth_phase` in `handlers.rs` runs the timed `Auth`/`AuthAck` handshake
  and filters broadcasts per list in both directions (`tests/ws_auth_test.rs`). Inbound
  mutations need a write token; `SocketGrants` verifies tokens again on every use, so
  revocation and expiry reach open sockets
- Read-only lists (`tests/read_only_test.rs`, `e2e/tests/read-only.spec.ts`): the client
  gets `INSUFFICIENT_PERMISSION` as `SyncError::ReadOnly`, distinct from a revocation.
  `ItemStore::is_read_only` hides editing in the UI and `apply_unified_mutation` refuses
  the mutation. Dashboard "Remove" forgets the list on this device only. Snapshots replace
  the local copy. A device keeps every token it is given for a list
  (`list_tokens.rs`) and uses the best one the server has not refused (write beats read, then
  later expiry). A list with no entry in `ItemStore::tokens` was made here and is writable; an
  entry without a usable token is neither. Expiry is the server's call: past `expires_at` the
  client asks it at every periodic sync until it refuses the token
- Bootstrap: `POST /api/lists` needs no `Authorization`; the client generates the list's
  first write token and sends it in the body, and `Database::register_list` stores list and
  token in one transaction. The same id with any other token gets 409 `LIST_TAKEN`. More
  tokens come from `POST /api/lists/{id}/tokens/authorized` (write token)
- Management: `GET /api/lists/{id}/tokens` lists a list's tokens (metadata, `is_current`)
  and `DELETE /api/lists/{id}/tokens/{token_id}` revokes one; both need a write token for
  that list. The list view's "Access" button (`access_panel.rs`) is the UI for it
- `auth_required` defaults to **true** (`config.rs`). `BOOTSTRAP_AUTH=off` bypasses all
  checks and logs a warning. CI deploys run with it on (`deployment/grab-anything.env`)
- Frontend stores tokens in the IndexedDB `tokens` store (one record per list with all its
  tokens, changed in one transaction because tabs share it), presents
  all usable ones in the WS handshake, and sends the list's best token as an `Authorization`
  header on every HTTP call (never in the URL — the request span logs the path only)
- Abuse limits: per-client rate limiting (`rate_limit.rs`; `RATE_LIMIT_PER_MINUTE`,
  `RATE_LIMIT_UNAUTH_PER_MINUTE`, `TRUST_PROXY_HEADERS`), 16 KiB / 64 KiB (`/api/items`) / 2 MiB
  (`/api/sync`) body limits, 256 KiB WebSocket frames, `WS_MAX_CONNECTIONS_PER_CLIENT` open sockets per client, sockets
  that answer no ping for 90 s are closed, `shared::validate_*` on every write

Threat model and known gaps: [SECURITY.md](./SECURITY.md).

### Idempotency Guarantees

**Critical**: All mutations MUST be idempotent. Applying 5 times = applying once.

```rust
// GOOD: Idempotent (sets absolute state)
SetComplete { id, completed: true }

// BAD: Non-idempotent (relative operation)
ToggleComplete(id)  // Toggling 5 times flips state 5 times!
```

**Add mutation** checks existence:
```rust
Mutation::ItemAdd(item) => {
    if !items.iter().any(|i| i.id == item.id) {
        items.push(item.clone());
    }
}
```

**Dependency Ordering** (`Mutation::sort_by_dependency()` in shared crate):
1. ListAdd (creates lists)
2. ListUpdate* (updates existing lists)
3. ItemAdd (creates items — requires list_id FK)
4. ItemUpdate* (updates existing items)
5. Deletes (cleanup operations)

### Position-Based Ordering

Items and lists use `position: String`, an **order key** from `shared::fractional`
(a port of rocicorp's fractional-indexing: base-62 digits, bytewise comparison, a key
always exists between any two keys, so the gap never exhausts):

```rust
let new_position = shared::fractional::key_between(before, after)?;   // e.g. "a0" < "a0V" < "a1"
```
`next_item_position` appends after the last key; `calculate_reorder_position` takes the
neighbours in the *resulting* order. `validate_position` rejects anything that is not a
well-formed key. Databases from before this change are converted on startup
(`Database::convert_numeric_positions_to_keys`).

Drag-and-drop uses **SortableJS 1.15.7**, vendored at `public/vendor/Sortable.min.js` (hash and upgrade steps in `public/vendor/README.md`) and precached by the service worker so it works offline. The `on_end` callback in `item_list_view.rs` calculates new fractional positions and emits `ItemUpdatePosition` mutations. The accessible path is **reorder mode** ("Reorder" button in the list header): per-row Move up/down buttons, an `aria-live` announcement per move, and `refocus_move_button` after each move, which scrolls to the button and picks the other one when the first becomes disabled. Both paths call `shared::calculate_reorder_position` on the same position-sorted visible slice.

**Never let a row that has the focus move in the DOM**: the browser would drop the focus, and with it
whatever is typed next. So the `rows` given to the item list's `<For>` keep their old order
(`keep_rows_in_place`; the `<For>` only adds and removes), and `arrange_rows` then puts the DOM in the
list's order by moving the other rows around the focused one. Refocusing after a move is not
enough: it saves the draft in Chromium and breaks an IME composition.

## Configuration System

### Frontend: Build-Time Config

Set via environment variables **during build**:

```bash
# Development (defaults)
trunk serve  # Uses http://localhost:3000

# Production
API_URL=https://api.example.com trunk build --release
```

Read in code via `FrontendConfig::get()` (`frontend/src/app_config.rs`).

### Backend: Runtime Config

Set via `.env` file or environment variables:

```bash
BIND_ADDRESS=0.0.0.0:3000          # Server bind address
DATABASE_URL=sqlite:grocery.db      # SQLite database path
CORS_ORIGINS=http://localhost:8080  # Comma-separated allowlist (enforced). "*" allows any origin, with a warning
STATIC_FILES_PATH=../frontend/dist  # Path to frontend build
RUST_LOG=backend=info               # Logging level
BOOTSTRAP_AUTH=on                   # Default on. "off" bypasses all token checks (warned)
RATE_LIMIT_PER_MINUTE=600           # Per-client cap on authenticated /api routes; 0 disables
RATE_LIMIT_UNAUTH_PER_MINUTE=60     # Per-client cap on POST /api/lists and WS upgrades
WS_MAX_CONNECTIONS_PER_CLIENT=50    # Open WebSockets per client; 0 disables
TRUST_PROXY_HEADERS=off             # "on" behind a reverse proxy so X-Forwarded-For identifies the client
MUTATION_RETENTION_DAYS=30          # Log rows older than this are pruned (0 keeps everything)
COMPACTION_INTERVAL_SECS=3600       # Seconds between compaction passes (0 disables)
```

## Key Component Interactions

### WebSocket Broadcast Flow

```
Client A makes change
    ↓
ItemStore::apply_unified_mutation()
    ↓
ws.send_mutation(mutation)
    ↓
Backend: handlers.rs::process_unified_mutation()
    ├─ Apply to SQLite (via db.apply_mutation())
    ├─ Log to mutations table
    └─ Broadcast via tokio::broadcast::channel (buffer: 1000)
        ↓
All connected WebSocket clients receive mutation
    ↓
Each client: apply_server_mutations() updates local state + IndexedDB
```

**AppState** manages the broadcast channel; every message is tagged with its list so
WebSocket tasks can filter per authorized list:
```rust
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<(Uuid, Mutation)>,
    pub ws_client_count: Arc<AtomicUsize>,
    pub mutation_count: Arc<AtomicU64>,
    pub ws_auth_timeout: Duration,   // 5 s in production
    pub ws_idle_timeout: Duration,   // 90 s; pings go out every third of it
    pub auth_required: bool,         // false only under BOOTSTRAP_AUTH=off
}
```

### Startup Sequence

```
1. main() → mount App component
2. Router: / → Dashboard, /list/:id → ItemListView
3. App() creates ItemStore
4. ItemStore::new():
   a. Load items + lists from IndexedDB → instant UI render
   b. Connect WebSocket → Auth handshake with all stored tokens → reconnection task (exponential backoff)
   c. Fetch from backend, merge with local state
   d. Start periodic sync task (5s interval)
5. UI interactive, all systems running
```

### Offline Edit Flow

```
1. WebSocket disconnected (no network)
2. User adds item
3. apply_unified_mutation():
   - Updates signals (instant UI feedback)
   - Saves item to IndexedDB
   - Queues mutation to pending_mutations (IndexedDB)
   - Detects WS disconnected → mutation stays queued
4. Periodic task (every 5s):
   - POST /api/sync with pending mutations
   - If network down: fails, retries next cycle
   - If network restored: mutations sent, server broadcasts
5. On browser reopen: IndexedDB persists, syncs on next load
```

## Common Patterns

### Leptos Reactivity

```rust
let items = RwSignal::new(Vec::new());

view! {
    <For
        each=move || items.get()
        key=|item| item.id
        children=|item| view! { <ItemView item=item /> }
    />
}
```

### Message Passing (DbService)

Actor-like pattern for async IndexedDB operations:
```rust
pub enum DbRequest {
    Add(Item),
    Update(Item),
    Delete(Uuid),
    LoadAll(mpsc::UnboundedSender<Vec<Item>>),
    SaveLists(Vec<List>),
    SavePendingMutations(Vec<Mutation>),
    LoadPendingMutations(mpsc::UnboundedSender<Vec<Mutation>>),
    ChangeTokens(Uuid, TokenChange),
    LoadTokens(Uuid, oneshot::Sender<ListTokens>),
    // ...
}
```

## Troubleshooting

### WebSocket Connection Issues

Check browser console for:
```
Frontend Configuration:
   API URL: http://localhost:3000
   WebSocket URL: ws://localhost:3000/api/ws
```

If frontend shows wrong URL, rebuild with correct `API_URL`.

### Duplicate Items

Mutations are idempotent — `Add` checks existence, `SetComplete` uses absolute state. Apply logic in `shared/src/lib.rs`.

### Build Errors

WASM optimization uses aggressive size settings:
```toml
[profile.release]
opt-level = 'z'
lto = true
codegen-units = 1
panic = 'abort'
```

## Deployment

A push to `master` deploys once every CI job passes (`deploy` in `.github/workflows/ci.yml`),
with a database backup and automatic rollback. Setup, manual rollback and what CI does *not*
update: [deployment/README.md](./deployment/README.md).

## Testing

### Backend Tests
```bash
cargo test -p backend
```
Integration tests: `tests/sync_integration_test.rs` (FK ordering, idempotency, cascade
deletes, tombstones, offline sync), `tests/auth_integration_test.rs` (403 without token,
wrong-list token, read-only token on writes), `tests/ws_auth_test.rs` (auth timeout,
per-list broadcast filtering), `tests/read_only_test.rs` (what a read token can and cannot
do over HTTP and WebSocket), `tests/hardening_test.rs` (rate limits, body limits,
validation, bypass mode, header tokens), `tests/item_fields_test.rs` (notes, per-field
conflicts, migrating a pre-notes database), `tests/deleted_item_test.rs` (late and repeated
changes to deleted items). `router::build_router` is shared with `main.rs`
so the tests run the real middleware stack.

### End-to-End Tests (Playwright)
```bash
cargo build -p backend && cd e2e && npm ci && npx playwright install && npx playwright test
```
`global-setup.ts` starts `target/debug/backend` on :17301 with a throw-away SQLite file
and `trunk serve` on :17380 (override with `E2E_BACKEND_PORT` / `E2E_FRONTEND_PORT`).
Projects: `firefox`, `webkit`, `chromium`; run one with `--project=webkit`. Rate limits are
disabled for the suite (it creates dozens of lists a minute from one IP). `a11y.spec.ts`
runs axe-core WCAG 2.2 AA checks; `reorder-mode.spec.ts` and `list-bootstrap.spec.ts`
cover the accessible reorder path and the list-registration flow; `item-details.spec.ts`
covers expanding, editing, undo and two devices editing one item; `deleted-item.spec.ts` covers
late changes and messages that would bring a deleted item back; `focus-on-reorder.spec.ts`
covers someone else changing the list while a field or button in it has the focus.

### Manual Testing

1. **Idempotency**: Apply same mutation multiple times
2. **Offline behavior**: DevTools → Offline, make changes, reconnect
3. **Multi-client sync**: Multiple browser tabs
4. **Browser reload**: Changes persist via IndexedDB

### Frontend Tests

```bash
cargo test -p frontend                                                  # native-target unit tests
cargo check -p frontend --all-targets --target wasm32-unknown-unknown   # compiles the wasm-bindgen tests
```
Tests cover deduplication, offline mutation pipeline, IndexedDB request variants, and sync payload serialization.
The `#[wasm_bindgen_test]` tests only compile for the wasm32 target; CI must check that target explicitly.

## Known Issues

See [AUDIT.md](./AUDIT.md) for the complete, dated risk assessment and
[SECURITY.md](./SECURITY.md) for the threat model. Headline open items as of 2026-09-12:

- Conflict resolution is last-write-wins per item field, and per list, on `updated_at`
  (AUDIT R4). Client and server apply the same rule: an update takes effect only if its
  `updated_at` is strictly newer than the field's; ties keep what is there. A device stamps
  `max(now, entity.updated_at + 1, its own last stamp + 1)` (`ItemStore::stamp`,
  `shared::next_updated_at`), so a lagging clock never loses to a value it has already
  seen; two devices editing the same field concurrently still resolve by clock

Resolved and no longer issues (kept here so nobody re-fixes them): CORS allowlist is
enforced; WebSocket reconnect has exponential backoff; HTTP sync fires on WS reconnect;
broadcast buffer is 1000 with `ResyncRequired` on overflow; capability tokens are
enforced on all data endpoints and the WebSocket; the mutation log is compacted and
clients resume from server sequence cursors (snapshot-first bootstrap); positions are
string order keys.
