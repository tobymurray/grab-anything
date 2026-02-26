# Grab Anything

A local-first, real-time sync to-do list built with Rust, Leptos (WASM), and Axum.

## Features

- **Local-first**: Works offline with IndexedDB persistence and service worker
- **Real-time sync**: WebSocket-based mutation broadcasting with HTTP fallback
- **Multi-list support**: Organize items into multiple lists with drag-and-drop reordering
- **Conflict resolution**: Last-Write-Wins using mutation timestamps
- **Idempotent mutations**: All operations safe to retry and deduplicate
- **PWA**: Installable, works offline, auto-updates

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

All state changes flow through a unified `Mutation` enum (9 variants covering list and item CRUD). Mutations are idempotent, dependency-sorted, and applied consistently across IndexedDB (frontend), in-memory signals (UI), and SQLite (backend).

**Sync**: WebSocket for real-time broadcast, HTTP POST `/api/sync` as periodic fallback (every 5s). Pending mutations queue in IndexedDB for offline support.

See [CLAUDE.md](./CLAUDE.md) for full architectural details.

## Known Limitations

- Capability token auth system is built but not enforced on data endpoints
- CORS is hardcoded to allow all origins
- WebSocket reconnect uses fixed 2s delay with no backoff or immediate catch-up sync
- Broadcast channel buffer is 100; slow clients silently lose mutations

See [AUDIT.md](./AUDIT.md) for the complete risk assessment and [PLAN.md](./PLAN.md) for the roadmap.

## Testing

```bash
cargo test --workspace                # All tests (58 across 3 crates)
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
```

## Deployment

```bash
./deploy.sh
```

Deploys to VPS via SSH. Backend runs as systemd service behind Caddy reverse proxy with automatic HTTPS.
