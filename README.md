# Grab Anything

A local-first, real-time sync application for managing lists and items, built with Rust, Leptos, and Axum.

## Features

- **Local-first**: Works offline with IndexedDB persistence
- **Real-time sync**: WebSocket-based mutation broadcasting
- **Multi-list support**: Organize items into multiple lists
- **Conflict-free**: Last-Write-Wins conflict resolution
- **Idempotent mutations**: Safe retry and duplicate handling
- **CRDT architecture**: Operation-based mutation system

## Documentation

- **[API.md](./API.md)** - API usage guide with examples
- **[openapi.yaml](./openapi.yaml)** - Complete OpenAPI 3.0 specification
- **[CLAUDE.md](./CLAUDE.md)** - Development guide for Claude Code
- **[LOCAL_FIRST_PLAN.md](./LOCAL_FIRST_PLAN.md)** - Architecture details

## Quick Start

### Prerequisites

- Rust (latest stable)
- `trunk` CLI: `cargo install trunk`
- WebAssembly target: `rustup target add wasm32-unknown-unknown`

### Running Locally

**Terminal 1 - Backend:**
```bash
cargo run -p backend
```

**Terminal 2 - Frontend:**
```bash
cd crates/frontend
trunk serve
```

Navigate to http://localhost:8080

## Project Structure

```
grab-anything/
├── crates/
│   ├── backend/       # Axum server (REST + WebSocket)
│   ├── frontend/      # Leptos WebAssembly app
│   └── shared/        # Shared types and mutation logic
├── openapi.yaml       # API specification
├── API.md            # API documentation
└── CLAUDE.md         # Development guide
```

## Frontend (Leptos + Trunk)

The frontend is built as a WebAssembly application using Trunk.

### Prerequisites

Install Trunk:

``` bash
cargo install trunk
```

Add the required WebAssembly target:

``` bash
rustup target add wasm32-unknown-unknown
```

### Building the frontend

From the project root:

``` bash
cd crates/frontend
trunk build --release
```

The compiled output is written to:

    crates/frontend/dist/

### Development mode

For live-reloading during development:

``` bash
cd crates/frontend
trunk serve
```

This starts a local HTTP server and rebuilds automatically when files
change.

### Deployment

The `dist/` directory contains all files needed for static hosting
(HTML, JS, WASM, and assets). These files can be deployed to any web
server or included in an automated CI build artifact.
