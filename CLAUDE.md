# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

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
- WebSocket client      - Helper functions     - REST API
- SortableJS reorder    - Serde types          - Mutation logging
- Service worker        - Permission           - Capability tokens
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
    ItemDelete(Uuid),
}
```

**Key properties:**
- **Unified system**: Single mutation type for both lists and items
- **Idempotent**: Safe to apply multiple times
- **Dependency-aware**: `Mutation::sort_by_dependency()` ensures lists sync before items
- **Offline-capable**: Queue mutations locally, sync when online
- **Shared helpers**: `equals_for_dedup()`, `target_id()`, `list_id()`, `mutation_type()` in shared crate

### Sync Strategy: Dual-Channel

**Primary: WebSocket** (real-time, bidirectional)
- Client connects to `ws://backend/api/ws`
- Sends mutations immediately when user makes changes
- Receives mutations from other clients via broadcast
- Auto-reconnects with exponential backoff (1s→30s cap), resets on success

**Fallback: HTTP** (periodic polling)
- POST `/api/sync` with pending mutations + `last_sync_timestamp`
- Server returns mutations since timestamp
- Runs every 5 seconds via periodic task
- Also used for initial full sync on startup

**Decision logic** (in `ItemStore::apply_unified_mutation`):
```
if ws.is_connected():
    send via WebSocket → instant broadcast to other clients
else:
    queue to pending_mutations → HTTP sync picks up in ≤5 seconds
```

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
    // NOTE: Item mutations persist individually.
    // List mutations do NOT persist individually (known gap).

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

**Important**: `create_list()` and `delete_list()` now route through `apply_unified_mutation()` (fixed in Phase 2.2).

### Database Layers

**Frontend: IndexedDB** (`frontend/src/db_service.rs`)
- Actor-like message passing architecture
- Background task processes requests via `unbounded_channel`
- Four object stores:
  - `store`: Item objects with `id` as key path
  - `lists`: List objects with `id` as key path
  - `pending_mutations`: Queued mutations for offline support
  - `tokens`: Capability tokens for list access
- Schema version 5

**Backend: SQLite** (`backend/src/db.rs`)
- Five tables:
  - `lists`: List state (id, name, position, is_default, timestamps)
  - `items`: Item state (id, list_id FK, title, completed, position, timestamps)
  - `mutations`: Unified audit log (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number)
  - `deleted_lists`: Tombstones to prevent resurrection
  - `share_tokens`: Capability token storage (hashed)
- FK enforcement: `Database::new()` sets `.foreign_keys(true)` via `SqliteConnectOptions` (explicit since Phase 1.5)
- Mutation logs enable sync: client sends `last_sync_timestamp`, gets all mutations since then

### Capability Token System

`backend/src/capability.rs` — Token-based access control (built but **not enforced** on data endpoints).

- SHA-256 hashed token storage
- Bootstrap flow: first token for a list requires no auth
- CRUD endpoints: POST/DELETE `/api/lists/{id}/tokens`
- Frontend creates bootstrap tokens on list creation, stores in IndexedDB
- Frontend includes tokens in HTTP sync requests

**Current status**: All data endpoints (CRUD, sync, WebSocket) are unauthenticated. Token management endpoints exist but auth middleware is not applied to data routes.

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

Items and lists use `position: f64` for conflict-free reordering:

```rust
let new_position = (before.position + after.position) / 2.0;
```

Drag-and-drop uses **SortableJS** (loaded from CDN in `index.html`), which handles mobile touch events. The `on_end` callback in `item_list_view.rs` calculates new fractional positions and emits `ItemUpdatePosition` mutations.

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
CORS_ORIGINS=http://localhost:8080  # NOTE: Currently ignored, always allows Any
STATIC_FILES_PATH=../frontend/dist  # Path to frontend build
RUST_LOG=backend=info               # Logging level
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

**AppState** manages broadcast channel:
```rust
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<Mutation>,
}
```

### Startup Sequence

```
1. main() → mount App component
2. Router: / → Dashboard, /list/:id → ItemListView
3. App() creates ItemStore
4. ItemStore::new():
   a. Load items + lists from IndexedDB → instant UI render
   b. Connect WebSocket → spawns reconnection task (exponential backoff)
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
    SaveToken(StoredToken),
    LoadToken(Uuid, mpsc::UnboundedSender<Option<StoredToken>>),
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

## Testing

### Backend Tests
```bash
cargo test -p backend
```
Integration tests in `tests/sync_integration_test.rs` cover FK ordering, idempotency, cascade deletes, tombstone prevention, and offline sync scenarios.

### Manual Testing

1. **Idempotency**: Apply same mutation multiple times
2. **Offline behavior**: DevTools → Offline, make changes, reconnect
3. **Multi-client sync**: Multiple browser tabs
4. **Browser reload**: Changes persist via IndexedDB

### Frontend Tests

```bash
cargo test -p frontend
```
Tests cover deduplication, offline mutation pipeline, IndexedDB request variants, and sync payload serialization.

## Known Issues

See [AUDIT.md](./AUDIT.md) for the complete risk assessment. Key open issues:

- CORS config ignored (always allows Any) — Phase 5.1
- ~~WebSocket reconnect uses fixed 2s delay, no backoff~~ — Fixed (Phase 5.2): exponential backoff 1s→30s cap
- ~~No HTTP sync triggered on WebSocket reconnect~~ — Fixed (Phase 5.3): immediate HTTP sync on reconnect
- ~~Broadcast channel buffer is 100; lagged clients silently lose mutations~~ — Fixed (Phase 5.4): buffer 1000, ResyncRequired on overflow
- Capability token system built but not enforced on data endpoints — Phase 6
