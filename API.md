# API Documentation

**OpenAPI Specification**: See [openapi.yaml](./openapi.yaml) for the complete API specification.

## Quick Reference

### Base URL
- **Development**: `http://localhost:3000`
- **Production**: Configure via environment variables

### Authentication

A capability-based token system exists but is **not currently enforced** on data endpoints. All CRUD, sync, and WebSocket endpoints are accessible without authentication. Token management endpoints are available for future enforcement.

### Request Tracing

Every request receives an `X-Request-Id` header (UUID v4) for correlation. The ID is propagated to the response and included in structured log spans.

---

## REST API Endpoints

### Health Check

```http
GET /health
```

Returns `"OK"` if server is running.

---

### Items

#### Get All Items
```http
GET /api/items
```

Returns all items across all lists.

#### Create Item
```http
POST /api/items
Content-Type: application/json

{
  "title": "Buy milk"
}
```

Creates a new item in the default list. If no lists exist, creates one on-demand.

#### Update Item
```http
POST /api/items/{id}
Content-Type: application/json

{
  "title": "Buy organic milk",
  "completed": true,
  "position": 1.5
}
```

All fields are optional. Only provided fields will be updated.

#### Delete Item
```http
DELETE /api/items/{id}
```

Returns `204 No Content` on success.

---

### Lists

#### Get All Lists
```http
GET /api/lists
```

Returns all lists ordered by position.

#### Create List
```http
POST /api/lists
Content-Type: application/json

{
  "id": "660e8400-e29b-41d4-a716-446655440000",
  "name": "Work Tasks",
  "position": 2.0,
  "is_default": false
}
```

Idempotent — if list with given ID exists, returns existing list.

---

### Mutation Sync

#### Sync Mutations
```http
POST /api/sync
Content-Type: application/json

{
  "mutations": [...],
  "last_sync_timestamp": 1703001500000,
  "device_id": "frontend-abc123"
}
```

**Response:**
```json
{
  "mutations": [...],
  "timestamp": 1703001700000
}
```

**Flow:**
1. Client sends pending mutations + last sync timestamp + device_id
2. Server applies client mutations (with automatic dependency ordering)
3. Server returns all mutations since last sync timestamp (excluding those from same device_id)
4. Client applies server mutations with LWW timestamp comparison

The `device_id` is a stable per-browser identifier stored in `localStorage`. It prevents a device from receiving its own mutations back during sync.

---

### Capability Tokens

#### Create Bootstrap Token (unauthenticated)
```http
POST /api/lists/{list_id}/tokens
Content-Type: application/json

{
  "permission": "write",
  "device_id": "optional-device-id",
  "expires_at": null
}
```

Only works when **no tokens exist** for the list (bootstrap case). Returns a token string that grants access.

#### Create Token (authenticated)
```http
POST /api/lists/{list_id}/tokens/authorized?token={existing_write_token}
Content-Type: application/json

{
  "permission": "read",
  "device_id": "optional-device-id",
  "expires_at": null
}
```

Requires an existing write token for the list.

#### Get Token Info
```http
GET /api/tokens/info?token={token}
```

Returns permission level and metadata for the given token.

#### Revoke Token
```http
DELETE /api/tokens/revoke?token={token_to_revoke}
```

Requires write permission on the token being revoked.

---

## WebSocket API

### Connection

```
ws://localhost:3000/api/ws
```

No authentication required. Real-time bidirectional mutation sync.

### Message Types

#### UnifiedMutation (bidirectional)
```json
{
  "type": "UnifiedMutation",
  "mutation": {
    "type": "ItemAdd",
    "item": { ... }
  },
  "timestamp": 1703001600000,
  "device_id": "frontend-abc123",
  "sequence_number": 42
}
```

#### ResyncRequired (server → client)
```json
{
  "type": "ResyncRequired",
  "missed": 5
}
```

Sent when the broadcast channel overflows and the client has fallen behind. The `missed` field indicates how many mutations were lost. On receipt, the client triggers an immediate HTTP sync to catch up.

#### Ping/Pong
```json
{"type": "Ping"}
{"type": "Pong"}
```

---

## Mutation Types

All 9 mutations are **idempotent** (safe to apply multiple times).

### List Mutations

| Type | Payload |
|------|---------|
| `ListAdd` | `{ list: List }` |
| `ListUpdateName` | `{ id, name, updated_at }` |
| `ListUpdatePosition` | `{ id, position, updated_at }` |
| `ListDelete` | `Uuid` |

### Item Mutations

| Type | Payload |
|------|---------|
| `ItemAdd` | `{ item: Item }` |
| `ItemUpdateTitle` | `{ id, title, updated_at }` |
| `ItemSetComplete` | `{ id, completed, updated_at }` |
| `ItemUpdatePosition` | `{ id, position, updated_at }` |
| `ItemDelete` | `Uuid` |

All update mutations carry an `updated_at` timestamp (milliseconds since Unix epoch) used for Last-Write-Wins conflict resolution.

### Dependency Ordering

Mutations are automatically sorted before application:

1. **ListAdd** — Creates lists
2. **ListUpdate*** — Updates existing lists
3. **ItemAdd** — Creates items (requires parent list)
4. **ItemUpdate*** — Updates existing items
5. **Deletes** — Cleanup operations

---

## IndexedDB Schema (Frontend)

Version 5, four object stores:

| Store | Key Path | Purpose |
|-------|----------|---------|
| `store` | `id` | Item objects |
| `lists` | `id` | List objects |
| `pending_mutations` | manual (`"pending"`) | Queued mutations for offline support |
| `tokens` | `list_id` | Capability tokens for list access |

Items and lists are individually persisted on every mutation (add, update, delete). Pending mutations are saved as a single array under the key `"pending"` and cleared after successful sync.

---

## Error Handling

| Status | Meaning |
|--------|---------|
| `200` | Success |
| `204` | Success (no content, e.g. DELETE) |
| `400` | Bad request (invalid input, FK violation) |
| `401` | Unauthorized (token endpoints only) |
| `404` | Not found |
| `500` | Internal server error |

Errors are returned as plain text.

---

## Sync Error Classification

The frontend classifies sync errors for retry logic:

| Error Type | Retriable | Examples |
|------------|-----------|----------|
| `Network` | Yes | Connection refused, DNS failure |
| `ServerError` | Yes | 500, 502, 503 |
| `ClientError` (408, 429) | Yes | Timeout, rate limited |
| `ClientError` (other) | No | 400 Bad Request |
| `ForeignKeyViolation` | No | Item references nonexistent list |
| `TokenAuthenticationFailed` | No | Invalid or revoked token |
| `SerializationError` | No | Malformed JSON |

Non-retriable mutations are moved to a `failed_mutations` signal and removed from the pending queue.
