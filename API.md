# API Documentation

**OpenAPI Specification**: See [openapi.yaml](./openapi.yaml) for the complete API specification.

## Quick Reference

### Base URL
- **Development**: `http://localhost:3000`
- **Production**: Configure via environment variables

### Authentication

A capability-based token system exists but is **not currently enforced** on data endpoints. All CRUD, sync, and WebSocket endpoints are accessible without authentication. Token management endpoints are available for future enforcement.

---

## REST API Endpoints

### Health Check

```http
GET /health
```

Returns "OK" if server is running.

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

Creates a new item. If no lists exist, creates a default list first.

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

---

### Lists

#### Get All Lists
```http
GET /api/lists
```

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
1. Client sends pending mutations + last sync timestamp
2. Server applies client mutations (with automatic dependency ordering)
3. Server returns all mutations since last sync timestamp
4. Client applies server mutations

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
POST /api/lists/{list_id}/tokens/authenticated?token={existing_write_token}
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
GET /api/lists/{list_id}/tokens/info?token={token}
```

Returns permission level and metadata for the given token.

#### Revoke Token
```http
DELETE /api/lists/{list_id}/tokens?token={token_to_revoke}&auth_token={write_token}
```

Requires a write token. Revokes the specified token.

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
| `ListUpdateName` | `{ id, name }` |
| `ListUpdatePosition` | `{ id, position }` |
| `ListDelete` | `Uuid` |

### Item Mutations

| Type | Payload |
|------|---------|
| `ItemAdd` | `{ item: Item }` |
| `ItemUpdateTitle` | `{ id, title }` |
| `ItemSetComplete` | `{ id, completed }` |
| `ItemUpdatePosition` | `{ id, position }` |
| `ItemDelete` | `Uuid` |

### Dependency Ordering

Mutations are automatically sorted before application:

1. **ListAdd** — Creates lists
2. **ListUpdate*** — Updates existing lists
3. **ItemAdd** — Creates items (requires parent list)
4. **ItemUpdate*** — Updates existing items
5. **Deletes** — Cleanup operations

---

## Error Handling

| Status | Meaning |
|--------|---------|
| `200` | Success |
| `400` | Bad request (invalid input) |
| `401` | Unauthorized (token endpoints only) |
| `404` | Not found |
| `500` | Internal server error |

Errors are returned as plain text.
