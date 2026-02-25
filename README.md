# Grab Anything

A local-first, real-time sync application for managing lists and items, built with Rust, Leptos (WASM), and Axum.

## Features

- **Local-first**: Works offline with IndexedDB persistence and service worker
- **Real-time sync**: WebSocket-based mutation broadcasting with HTTP fallback
- **Multi-list support**: Organize items into multiple lists
- **Idempotent mutations**: All operations safe to retry and deduplicate
- **Drag-and-drop reordering**: SortableJS-powered item reordering with fractional positions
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
│   └── shared/        # Mutation enum, Item/List types, shared helpers
├── deployment/        # Systemd service, Caddyfile
├── openapi.yaml       # OpenAPI 3.0 specification
└── API.md             # API usage guide
```

## Architecture

All state changes flow through a unified `Mutation` enum (9 variants covering list and item CRUD). Mutations are idempotent, dependency-sorted, and applied consistently across IndexedDB (frontend), in-memory signals (UI), and SQLite (backend).

**Sync**: WebSocket for real-time broadcast, HTTP POST `/api/sync` as periodic fallback (every 5s). Pending mutations queue in IndexedDB for offline support.

See [CLAUDE.md](./CLAUDE.md) for full architectural details.

## Known Limitations

- Conflict resolution is "last mutation processed wins", not true timestamp-based LWW
- List changes received via HTTP sync are not written to IndexedDB; they are lost on reload if the backend is offline at that point (local list creation and WebSocket-received lists are persisted correctly)
- Capability token auth system is built but not enforced on data endpoints
- CORS is hardcoded to allow all origins

See [AUDIT.md](./AUDIT.md) for the complete risk assessment and roadmap.

## Deployment

```bash
./deploy.sh
```

Deploys to VPS via SSH. Backend runs as systemd service behind Caddy reverse proxy with automatic HTTPS.
