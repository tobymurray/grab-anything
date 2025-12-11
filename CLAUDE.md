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

# Clean build artifacts
cargo clean
```

## Architecture Overview

This is a **local-first, real-time sync application** using Rust/Leptos with a mutation-based CRDT architecture.

### Three-Tier Structure

```
Frontend (WASM)          Shared Types           Backend (Axum)
- Leptos UI             - Item                 - SQLite database
- IndexedDB             - ItemMutation         - WebSocket broadcast
- WebSocket client      - Serde types          - REST API
```

### Data Flow: Mutation-Based Sync

All state changes are expressed as **idempotent mutations** (`ItemMutation` enum in `shared/src/lib.rs`):

```rust
pub enum ItemMutation {
    Add(Item),                              // Create item
    UpdateTitle { id, title },              // Modify title
    SetComplete { id, completed },          // Set completion state
    UpdatePosition { id, position },        // Reorder
    Delete(Uuid),                           // Remove
}
```

**Why mutations?**
- Replayable and idempotent (can apply multiple times safely)
- Work offline (queue locally, sync when online)
- Applied consistently across IndexedDB, in-memory state, and SQLite
- Enable audit trail via mutation logs

### Sync Strategy: Dual-Channel

**Primary: WebSocket** (real-time, bidirectional)
- Client connects to `ws://backend/api/ws`
- Sends mutations immediately when user makes changes
- Receives mutations from other clients via broadcast
- Auto-reconnects on disconnect

**Fallback: HTTP** (periodic polling)
- Used when WebSocket disconnected
- POST `/api/sync` with pending mutations + `last_sync_timestamp`
- Server returns mutations since timestamp
- Runs every 5 seconds via periodic task

**Decision logic** (in `ItemStore::apply_mutation`):
```
if ws.is_connected():
    send via WebSocket → instant broadcast to other clients
else:
    queue to pending_mutations → HTTP sync picks up in ≤5 seconds
```

### State Management: ItemStore

`frontend/src/store.rs` - The **single source of truth** coordinating:

1. **In-memory state**: `RwSignal<Vec<Item>>` (Leptos reactive)
2. **IndexedDB**: Persistent local storage (survives browser reload)
3. **WebSocket**: Real-time sync channel
4. **HTTP sync**: Fallback and periodic sync
5. **Pending mutations**: Queue for offline changes

When user makes change → `apply_mutation()`:
```rust
pub fn apply_mutation(&self, mutation: ItemMutation) {
    // 1. Update in-memory state (UI auto-updates)
    self.items.update(|items| mutation.apply(items));

    // 2. Persist to IndexedDB (async, non-blocking)
    self.db.persist(mutation);

    // 3. Send to server
    if self.ws.is_connected() {
        self.ws.send_mutation(mutation);  // Real-time
    } else {
        self.pending_mutations.push(mutation);  // Queue for HTTP
    }
}
```

### Database Layers

**Frontend: IndexedDB** (`frontend/src/db_service.rs`)
- Actor-like message passing architecture
- Background task processes requests via `unbounded_channel`
- Stores `Item` objects directly with `id` as key path
- Schema version 3

**Backend: SQLite** (`backend/src/db.rs`)
- Two tables:
  - `items`: Current state (id, title, completed, position, timestamps)
  - `mutations`: Audit log (mutation_type, item_id, data, timestamp, device_id)
- Mutation logs enable sync: client sends `last_sync_timestamp`, gets all mutations since then
- Event sourcing: can reconstruct state from mutation history

### Idempotency Guarantees

**Critical**: All mutations MUST be idempotent. Applying 5 times = applying once.

Examples:
```rust
// ✅ GOOD: Idempotent (sets absolute state)
SetComplete { id, completed: true }

// ❌ BAD: Non-idempotent (relative operation)
ToggleComplete(id)  // Toggling 5 times flips state 5 times!
```

**Add mutation** checks existence:
```rust
ItemMutation::Add(item) => {
    if !items.iter().any(|i| i.id == item.id) {
        items.push(item.clone());  // Only add if new
    }
}
```

This prevents duplicates when:
- Mutation sent via both WebSocket and HTTP
- Retry after network timeout
- Receiving own mutation back from broadcast

### Position-Based Ordering

Items use `position: f64` (not array indices) for conflict-free reordering:

```rust
// Insert between two items
let new_position = (before.position + after.position) / 2.0;

// Examples:
// [1.0, 2.0, 3.0] → insert between 1 and 2 → [1.0, 1.5, 2.0, 3.0]
// Works offline: no need to coordinate with server
// Scales: fractional positions never collide
```

## Configuration System

### Frontend: Build-Time Config

Set via environment variables **during build**:

```bash
# Development (defaults)
trunk serve  # Uses http://localhost:3000

# Production
export API_URL=https://api.example.com
export ENVIRONMENT=production
trunk build --release
```

Read in code via `FrontendConfig::get()` (`frontend/src/app_config.rs`):
```rust
let config = FrontendConfig::get();
let ws_url = config.ws_endpoint();  // Derives from API_URL
```

### Backend: Runtime Config

Set via `.env` file or environment variables:

```bash
BIND_ADDRESS=0.0.0.0:3000          # Server bind address
DATABASE_URL=sqlite:grocery.db      # SQLite database path
CORS_ORIGINS=http://localhost:8080  # Comma-separated allowed origins
STATIC_FILES_PATH=../frontend/dist  # Path to frontend build
RUST_LOG=backend=info               # Logging level
```

## Key Component Interactions

### WebSocket Broadcast Flow

```
Client A makes change
    ↓
ItemStore::apply_mutation()
    ↓
ws.send_mutation(mutation)
    ↓
Backend: handlers.rs::process_client_mutation()
    ├─ Apply to SQLite
    ├─ Log to mutations table
    └─ Broadcast via tokio::broadcast::channel
        ↓
All connected WebSocket clients receive mutation
    ↓
Each client: apply_mutation() updates local state + IndexedDB
```

**AppState** manages broadcast channel:
```rust
pub struct AppState {
    pub db: Database,
    pub mutation_tx: broadcast::Sender<ItemMutation>,
}
```

### Startup Sequence

```
1. main() → mount ItemListView
2. ItemListView creates ItemStore
3. ItemStore::new():
   a. Load from IndexedDB → instant UI render
   b. Connect WebSocket → spawns reconnection task
   c. If sync enabled: fetch from server (background, non-blocking)
   d. Start periodic sync task (checks pending_mutations every 5s)
4. UI interactive, all systems running
```

### Offline Edit Flow

```
1. WebSocket disconnected (no network)
2. User adds item
3. apply_mutation():
   - Updates UI (instant feedback)
   - Saves to IndexedDB (persists across browser reload)
   - Detects WS disconnected → queues to pending_mutations
4. Periodic task (every 5s):
   - POST /api/sync with pending mutations
   - If network down: fails, retries next cycle
   - If network restored: mutations sent, server broadcasts
5. Even if browser closed: IndexedDB persists, syncs on next open
```

## Common Patterns

### Leptos Reactivity

Use `RwSignal` for reactive state:
```rust
let items = RwSignal::new(Vec::new());

// UI auto-updates when signal changes
view! {
    <For
        each=move || items.get()
        key=|item| item.id
        children=|item| view! { <ItemView item=item /> }
    />
}
```

### Message Passing (DbService)

Actor-like pattern for async operations:
```rust
pub enum DbRequest {
    Add(Item),
    Update(Item),
    Delete(Uuid),
    LoadAll(mpsc::UnboundedSender<Vec<Item>>),
}

// Send request
self.sender.with_value(|tx| {
    tx.unbounded_send(DbRequest::Add(item))
});

// Background task processes
while let Some(request) = rx.next().await {
    match request {
        DbRequest::Add(item) => {
            // IndexedDB transaction
            db.transaction(&["store"]).rw().run(|tx| async {
                tx.object_store("store")?.add(&js_val).await
            })
        }
    }
}
```

### Drag-and-Drop Reordering

Uses HTML5 DataTransfer API:
```rust
// On drag start (item_view.rs)
on:dragstart=move |ev: web_sys::DragEvent| {
    ev.data_transfer().set_data("text/plain", &id.to_string());
}

// On drop (drop_zone.rs)
on:drop=move |ev: web_sys::DragEvent| {
    let dragged_id = ev.data_transfer().get_data("text/plain");
    store.reorder_between(dragged_id, before_id, after_id);
}
```

## Troubleshooting

### WebSocket Connection Issues

Check console for:
```
📋 Frontend Configuration:
   API URL: http://localhost:3000
   WebSocket URL: ws://localhost:3000/api/ws
```

If frontend shows wrong URL:
```bash
# Rebuild with correct API_URL
cd crates/frontend
API_URL=http://localhost:3000 trunk build --release
```

Backend logs should show:
```
✅ WebSocket connected to: ws://localhost:3000/api/ws
📥 WS received: Mutation { ... }
```

### Duplicate Items

Check that mutations are idempotent:
- `Add` checks existence before inserting
- `SetComplete` uses absolute state (not toggle)
- Apply logic in `shared/src/lib.rs::ItemMutation::apply()`

### Build Errors

**WASM optimization errors**: The Cargo.toml release profile uses aggressive size optimization. If wasm-opt fails, it's disabled in Trunk.toml.

Current optimizations:
```toml
[profile.release]
opt-level = 'z'      # Size over speed
lto = true           # Link-time optimization
codegen-units = 1    # Better inlining
panic = 'abort'      # Smaller binaries
```

## Testing Strategy

When adding features:

1. **Idempotency**: Ensure mutations can be applied multiple times safely
2. **Offline behavior**: Test with network disabled (DevTools → Offline)
3. **Multi-client sync**: Open multiple browser tabs, verify real-time updates
4. **Browser reload**: Changes should persist via IndexedDB

## Performance Considerations

- **WASM bundle size**: Currently optimized to ~300KB (gzipped ~70KB)
- **Virtual scrolling**: Not implemented. With 1000+ items, consider `leptos_use::use_virtual_list`
- **Debouncing**: Title edits immediately save. For high-frequency updates, consider debouncing
- **IndexedDB batching**: Each mutation = one transaction. For bulk operations, batch into single transaction
