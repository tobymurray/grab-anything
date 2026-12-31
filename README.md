# Grab Anything

Shared to-do lists that work offline and sync in real time. A Rust workspace: an Axum and
SQLite backend, a Leptos (WebAssembly) frontend, and a crate of types and rules both sides use.

- Every edit is applied and saved on the device first, then synced. The app is an installable
  PWA and works with no network.
- Several lists, with drag-and-drop or button reordering, notes on items, and undo for deleting
  an item.
- Sharing is by link, read-only unless you choose full control. There are no accounts: whoever
  holds a list's link has that access. Read [SECURITY.md](./SECURITY.md) before putting it on the
  internet.

## Run it locally

You need stable Rust and:

```bash
cargo install trunk
rustup target add wasm32-unknown-unknown
```

Backend, in one terminal, from the repository root:

```bash
cargo run -p backend        # http://localhost:3000, database in ./grocery.db
```

Frontend, in another:

```bash
cd crates/frontend
trunk serve                 # http://localhost:8080, reloads on change
```

The backend warns that `STATIC_FILES_PATH` does not exist. That is harmless here, because
`trunk serve` serves the frontend.

## Configuration

**Backend**: environment variables or a `.env` file, read at startup.
[.env.example](./.env.example) lists every variable with its default.

**Frontend**: environment variables read when it is compiled. No `.env` file is read.

| Variable | Default | Meaning |
|----------|---------|---------|
| `API_URL` | `http://localhost:3000` | Backend origin, without `/api` |
| `WS_URL` | `API_URL` with `ws://` or `wss://` | WebSocket origin, without `/api/ws` |
| `ENVIRONMENT` | `development` | `production` removes the browser setting that turns sync off |

```bash
cd crates/frontend
API_URL=https://example.com ENVIRONMENT=production trunk build --release   # output: dist/
```

## Documentation

| Document | For |
|----------|-----|
| [CLAUDE.md](./CLAUDE.md) | Changing the code: test commands, where things live, rules that must hold |
| [API.md](./API.md) | The HTTP and WebSocket protocol between frontend and backend |
| [SECURITY.md](./SECURITY.md) | What is protected, what is not, and how to run it safely |
| [PLAN.md](./PLAN.md) | Known limits, and what could be done next |
| [deployment/README.md](./deployment/README.md) | Setting up the server, deploying, backups, restoring |
