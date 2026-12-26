# Grab Anything

A local-first, real-time sync to-do list built with Rust, Leptos (WASM), and Axum.

## Features

- **Local-first**: Works offline with IndexedDB persistence and service worker
- **Real-time sync**: WebSocket-based mutation broadcasting with HTTP fallback
- **Multi-list support**: Organize items into multiple lists with drag-and-drop reordering
- **Expandable items**: tap an item to edit its summary, add notes or delete it (with undo)
- **Conflict resolution**: Last-Write-Wins per item field using mutation timestamps
- **Idempotent mutations**: All operations safe to retry and deduplicate
- **PWA**: Installable, works offline, auto-updates (60s polling)
- **Resilient sync**: Exponential backoff on disconnect, automatic catch-up on reconnect, overflow recovery via ResyncRequired

## Quick Start

### Prerequisites

- Rust (latest stable)
- `trunk` CLI: `cargo install trunk`
- WebAssembly target: `rustup target add wasm32-unknown-unknown`

### Running Locally

**Terminal 1 — Backend:**
```bash
cargo run -p backend
```

**Terminal 2 — Frontend:**
```bash
cd crates/frontend
trunk serve
```

Navigate to http://localhost:8080

## Project Structure

```
grab-anything/
├── crates/
│   ├── backend/       # Axum server (REST + WebSocket + SQLite)
│   ├── frontend/      # Leptos WASM app (IndexedDB + service worker)
│   └── shared/        # Mutation enum, Item/List types, LWW helpers
├── deployment/        # Systemd service, Caddyfile
├── openapi.yaml       # OpenAPI 3.0 specification
└── API.md             # API usage guide
```

## Architecture

All state changes flow through a unified `Mutation` enum (10 variants covering list and item CRUD). Mutations are idempotent, dependency-sorted, and applied consistently across IndexedDB (frontend), in-memory signals (UI), and SQLite (backend).

**Sync**: WebSocket for real-time broadcast, HTTP POST `/api/sync` as periodic fallback (every 5s). Pending mutations queue in IndexedDB for offline support. On WebSocket reconnect, an immediate HTTP sync fetches any missed mutations. If the broadcast channel overflows, the server sends `ResyncRequired` to trigger a full catch-up.

See [CLAUDE.md](./CLAUDE.md) for full architectural details.

## Security model

Every data endpoint and the WebSocket require a capability token scoped to exactly one
list (`Authorization: Bearer <token>`; share links carry it in the URL fragment). Auth is on by default; `CORS_ORIGINS`
is an enforced allowlist. Possession of a token *is* the authorization — see
[SECURITY.md](./SECURITY.md) for the threat model and its limits.

## Known Limitations

- LWW conflict resolution is per field: two people editing the same item's notes at once keep only the later version
- No logical clocks — wall-clock skew between devices can cause incorrect conflict resolution

See [AUDIT.md](./AUDIT.md) for the complete risk assessment and [PLAN.md](./PLAN.md) for the roadmap.

## Testing

```bash
cargo test --workspace                # 183 tests across 3 crates
cargo check -p frontend --all-targets --target wasm32-unknown-unknown
cd e2e && npx playwright test         # browser end-to-end tests
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
```

## Deployment

A push to `master` deploys once CI passes. The backend runs as a systemd service behind Caddy, which handles HTTPS. Setup and rollback: [deployment/README.md](./deployment/README.md).
