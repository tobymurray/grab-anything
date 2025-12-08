# Grocery List Backend

Axum 0.8 backend server with SQLite for the Grab Anything grocery list PWA. Supports CRDT-style synchronization across devices.

## Features

- **RESTful API** for CRUD operations on grocery items
- **WebSocket support** for real-time synchronization
- **Mutation log** for CRDT-style conflict resolution
- **SQLite database** with SQLx for type-safe queries
- **CORS enabled** for frontend development
- **Static file serving** for the built PWA

## API Endpoints

### Items

- `GET /api/items` - Get all items
- `POST /api/items` - Create a new item
  ```json
  {
    "title": "Milk"
  }
  ```
- `POST /api/items/:id` - Update an item
  ```json
  {
    "title": "Whole Milk",
    "completed": true
  }
  ```
- `DELETE /api/items/:id` - Delete an item

### Sync

- `POST /api/sync` - Sync mutations with server
  ```json
  {
    "mutations": [
      {
        "type": "Add",
        "id": "uuid",
        "title": "Bread",
        "completed": false
      }
    ],
    "last_sync_timestamp": 1234567890,
    "device_id": "device-123"
  }
  ```

### WebSocket

- `GET /api/ws` - WebSocket endpoint for real-time updates

## Development

### Prerequisites

- Rust 1.70+
- SQLite 3

### Setup

1. Copy environment variables:
   ```bash
   cp .env.example .env
   ```

2. (Optional) Edit `.env` to customize the database path:
   ```bash
   DATABASE_URL=sqlite:./data/grocery.db
   ```

3. Run the server:
   ```bash
   cargo run
   ```

   The server will start on `http://localhost:3000`

The database path defaults to `sqlite:grocery.db` if not specified in the `.env` file.

### Database

The SQLite database is automatically created and migrated on startup at `grocery.db`.

#### Schema

**items table:**
- `id` (TEXT, PRIMARY KEY) - UUID
- `title` (TEXT) - Item title
- `completed` (INTEGER) - Completion status (0/1)
- `created_at` (INTEGER) - Unix timestamp in milliseconds
- `updated_at` (INTEGER) - Unix timestamp in milliseconds

**mutations table:**
- `id` (INTEGER, PRIMARY KEY, AUTOINCREMENT)
- `mutation_type` (TEXT) - Type of mutation (add, update_title, toggle_complete, delete)
- `item_id` (TEXT) - UUID of affected item
- `data` (TEXT) - JSON serialized mutation
- `timestamp` (INTEGER) - Unix timestamp in milliseconds
- `device_id` (TEXT, NULLABLE) - Device identifier for tracking

## Architecture

### CRDT Sync Strategy

The backend implements a simple Last-Write-Wins (LWW) CRDT strategy:

1. All mutations are logged with timestamps
2. Clients sync their local mutations to the server
3. Server applies mutations and returns newer mutations to client
4. Conflicts are resolved by timestamp (newer wins)
5. WebSocket broadcasts keep all clients in sync in real-time

### State Management

- `AppState` holds the database connection and broadcast channel
- Mutations are broadcast to all connected WebSocket clients
- Each mutation is logged in the database for audit and sync

## Production Deployment

1. Build the frontend:
   ```bash
   cd ../frontend
   trunk build --release
   ```

2. Build the backend:
   ```bash
   cargo build --release
   ```

3. Run:
   ```bash
   ./target/release/backend
   ```

4. Configure reverse proxy (nginx/caddy) for HTTPS and proper WebSocket handling

## Future Enhancements

- [ ] Implement proper CRDT (e.g., Automerge or Yjs)
- [ ] Add user authentication
- [ ] Implement list sharing with permissions
- [ ] Add conflict resolution UI
- [ ] Implement tombstones for deleted items
- [ ] Add compaction for mutation log
- [ ] Multi-list support
- [ ] Offline-first with proper sync queuing