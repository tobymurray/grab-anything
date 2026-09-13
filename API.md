# API Documentation

**OpenAPI Specification**: See [openapi.yaml](./openapi.yaml) for the complete API specification.

## Quick Reference

### Base URL
- **Development**: `http://localhost:3000`
- **Production**: Configure via environment variables

### Authentication

Authentication is **enforced by default** using capability tokens (`crates/backend/src/capability.rs`). There are no accounts, logins, or sessions: possession of a token is the credential.

**Passing the token.** Every protected endpoint accepts the token in either of two places, checked in this order:

1. `Authorization: Bearer <token>` header (preferred)
2. `?token=<token>` query parameter (fallback, used only when no `Authorization` header is present)

**Scope.** A token grants access to **exactly one list** (`token.list_id`) with permission `read` or `write`. There is no token that spans multiple lists and no way to enumerate lists you do not hold a token for. A `write` token includes all `read` capabilities.

**403 semantics.** All auth failures are HTTP `403 Forbidden` with a plain-text body:

| Situation | Body |
|-----------|------|
| Token missing, malformed, unknown, expired, or revoked | `Invalid, expired, or revoked capability token` |
| `read` token used on a write operation | `Insufficient permissions for this operation` |
| Token is valid but the targeted item belongs to another list | `This token does not grant access to this item` |
| `/api/sync` payload contains a mutation for another list | `Mutation targets list <X> but token grants access to <Y>` |

The server never returns `401`.

**Unauthenticated endpoints.** `GET /health`, `POST /api/lists` (the only unauthenticated write; see [Create List](#create-list)), `POST /api/lists/{list_id}/tokens` (bootstrap, only while the list has zero tokens), and the token-management endpoints that take `?token=` explicitly. The WebSocket upgrade itself is unauthenticated; auth happens in-band immediately afterwards (see [WebSocket API](#websocket-api)).

**Opt-out (not recommended).** Setting the environment variable `BOOTSTRAP_AUTH=off` on the backend disables all token checks: every request is treated as a `write` token for the nil list, and WebSocket clients skip the Auth handshake and receive every broadcast. The server logs `BOOTSTRAP_AUTH=off — authentication bypassed` at startup. This exists only to bootstrap an already-deployed instance that predates tokens; set it back to `on` once every device holds a token. The default (`BOOTSTRAP_AUTH` unset or any value other than `off`) is enforced.

### CORS

`CORS_ORIGINS` (comma-separated) is honoured via `AllowOrigin::list`. If it contains `*` the server falls back to allowing any origin and logs a warning. Default: `http://localhost:8080`.

### Request Tracing

Every request receives an `X-Request-Id` header (UUID v4) for correlation. The ID is propagated to the response and included in structured log spans.

---

## REST API Endpoints

### Health Check

```http
GET /health
```

Returns `"OK"` if server is running. No authentication.

---

### Items

#### Get Items in the Token's List
```http
GET /api/items
Authorization: Bearer <token>
```

Returns all items in the list the token grants access to. Items in other lists are never returned. Works with `read` or `write` tokens.

#### Create Item
```http
POST /api/items
Authorization: Bearer <write-token>
Content-Type: application/json

{
  "title": "Buy milk"
}
```

Creates a new item in the token's list (not a "default" list; the target list is determined entirely by the token). Requires `write`; a `read` token gets `403`. The server generates the item ID and sets `position = max(existing) + 1.0`. The resulting `ItemAdd` mutation is logged and broadcast to WebSocket clients subscribed to that list.

#### Update Item
```http
POST /api/items/{id}
Authorization: Bearer <write-token>
Content-Type: application/json

{
  "title": "Buy organic milk",
  "completed": true,
  "position": 1.5
}
```

All fields are optional. Only provided fields whose value actually changes produce mutations (`ItemUpdateTitle`, `ItemSetComplete`, `ItemUpdatePosition`). Requires `write`. Returns `404` if the item does not exist, `403` if it exists but belongs to a list other than the token's.

#### Delete Item
```http
DELETE /api/items/{id}
Authorization: Bearer <write-token>
```

Returns `204 No Content` on success. Requires `write`. Returns `404` if the item does not exist, `403` if it belongs to a list other than the token's.

---

### Lists

#### Get the Token's List
```http
GET /api/lists
Authorization: Bearer <token>
```

Returns a **one-element array** containing the list the token grants access to, or an empty array if that list row has been deleted. Works with `read` or `write`. There is no endpoint that lists all lists.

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

**No token required.** This is the only unauthenticated write in the API and is the bootstrap step for a brand-new list: the client generates a UUID, creates the list here, then immediately mints its first token with [`POST /api/lists/{list_id}/tokens`](#create-bootstrap-token-unauthenticated). Until that token exists nobody (including the creator) can read or modify the list through the authenticated endpoints.

Idempotent on `id`: if a list with the given ID already exists the existing list is returned unchanged. The server sets `created_at` / `updated_at`.

---

### Mutation Sync

#### Sync Mutations
```http
POST /api/sync
Authorization: Bearer <write-token>
Content-Type: application/json

{
  "mutations": [
    {
      "ItemAdd": {
        "id": "550e8400-e29b-41d4-a716-446655440000",
        "list_id": "660e8400-e29b-41d4-a716-446655440000",
        "title": "Buy milk",
        "completed": false,
        "position": 1.0,
        "updated_at": 1703001600000
      }
    },
    {
      "ItemUpdateTitle": {
        "id": "550e8400-e29b-41d4-a716-446655440000",
        "list_id": "660e8400-e29b-41d4-a716-446655440000",
        "title": "Buy organic milk",
        "updated_at": 1703001601000
      }
    }
  ],
  "last_sync_timestamp": 1703001500000,
  "device_id": "frontend-abc123"
}
```

**Response:**
```json
{
  "mutations": [
    {
      "ItemSetComplete": {
        "id": "550e8400-e29b-41d4-a716-446655440000",
        "list_id": "660e8400-e29b-41d4-a716-446655440000",
        "completed": true,
        "updated_at": 1703001700000
      }
    },
    {
      "ListUpdateName": {
        "id": "660e8400-e29b-41d4-a716-446655440000",
        "name": "Groceries (shared)",
        "updated_at": 1703001650000
      }
    }
  ],
  "timestamp": 1703001700000
}
```

**Requires a `write` token, even for a pull-only sync with `"mutations": []`.** A `read` token gets `403`.

**Flow:**
1. **Client** dependency-orders its pending mutations with `Mutation::sort_by_dependency` (ListAdd, ListUpdate\*, ItemAdd, ItemUpdate\*, then deletes) and sends them with `last_sync_timestamp` and `device_id`.
2. Server verifies that **every** mutation's `list_id()` equals the token's list. A mutation that targets another list is rejected with `403 Mutation targets list <X> but token grants access to <Y>`. The check and the apply happen per mutation in a single pass, so mutations earlier in the array than the rejected one have already been applied and logged.
3. Server applies the mutations **in the order received**. The server does not reorder them. Each one is logged to the `mutations` table (with the request's `device_id` and its index as `sequence_number`) and broadcast to WebSocket subscribers of the list. If a mutation fails to apply (foreign-key violation, resurrecting a tombstoned list, etc.) the request stops and returns `400` with the error text; mutations applied before the failure stay applied.
4. Server returns every logged mutation for the token's list with `timestamp > last_sync_timestamp` (all of them when `last_sync_timestamp` is `null`), ordered by timestamp. **The caller's own mutations are not filtered out** by `device_id`; `device_id` is recorded for audit only. Because every mutation is idempotent, re-applying your own mutations is harmless.
5. Client applies the returned mutations with last-write-wins on `updated_at`, then stores the response `timestamp` as its next `last_sync_timestamp`.

The `device_id` is a stable per-browser identifier stored in `localStorage`. It appears in the mutation audit log and in WebSocket `UnifiedMutation` frames.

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

Creates the **first** token for a list. Works only while **zero tokens exist** for the list. Once any token exists this returns `400 Tokens already exist. Use authenticated endpoint with write permission.` Returns `404` if the list does not exist and `400 Invalid permission` if `permission` is not `read`/`write`.

The raw token is returned once; the server stores only its SHA-256 hash.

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

Mints an additional token for the list. Requires an existing **write** token **for that same list**, passed as the `token` query parameter (this endpoint does not read the `Authorization` header). `403` if the token is invalid, read-only, or belongs to a different list.

#### Get Token Info
```http
GET /api/tokens/info?token={token}
```

Returns `list_id`, `list_name`, `permission`, `created_at`, `expires_at` for the given token. Works with `read` or `write` tokens. `403` if the token is invalid, expired, revoked, or its list no longer exists.

#### Revoke Token
```http
DELETE /api/tokens/revoke?token={token_to_revoke}
```

Revokes the token passed in the query parameter (self-revocation). The token must itself be a valid **write** token; a `read` token cannot be revoked through this endpoint and gets `403`. Returns `204` on success. Revocation is immediate and permanent.

---

## WebSocket API

### Connection

```
ws://localhost:3000/api/ws
```

Real-time bidirectional mutation sync, scoped to the lists the client can prove access to.

### Auth Handshake

The HTTP upgrade carries no credentials. Authentication happens **in-band** immediately after the upgrade (unless `BOOTSTRAP_AUTH=off`, in which case the handshake is skipped and the client receives every broadcast):

1. Client connects. The server starts a **5-second** auth timer.
2. Client sends a text frame with one or more raw (un-hashed) capability tokens:
   ```json
   {"type": "Auth", "tokens": ["Zm9vYmFyYmF6cXV4MTIzNDU2", "..."]}
   ```
   Any other frames received during the window are ignored.
3. Server verifies each token. Invalid, expired, or revoked tokens are skipped (logged server-side); the `list_id` of each valid token is added to the connection's subscription set.
4. Server replies:
   ```json
   {"type": "AuthAck", "subscribed_lists": ["660e8400-e29b-41d4-a716-446655440000"]}
   ```
   `subscribed_lists` may be empty if no token verified; the connection stays open but receives and accepts nothing.
5. If no `Auth` frame arrives within 5 s, or the client closes first, the server closes the socket.

After the handshake the server **only forwards broadcasts** whose `list_id` is in the subscription set, and **only accepts inbound `UnifiedMutation` frames** whose mutation `list_id()` is in the set. Mutations for other lists are dropped with a server-side warning; no error frame is sent. Applying failures (e.g. tombstoned list) are likewise logged, not reported. Both `read` and `write` tokens subscribe to broadcasts; the WebSocket path does not currently distinguish read from write for inbound mutations.

### Message Types

All WebSocket messages are **internally tagged** with a `type` property (`#[serde(tag = "type")]` on `WsMessage`). Note this differs from `Mutation`, which is externally tagged.

#### Auth (client → server)
```json
{"type": "Auth", "tokens": ["<raw token>", "<raw token>"]}
```

#### AuthAck (server → client)
```json
{"type": "AuthAck", "subscribed_lists": ["<list uuid>", "<list uuid>"]}
```

#### UnifiedMutation (bidirectional)
```json
{
  "type": "UnifiedMutation",
  "mutation": {
    "ItemAdd": {
      "id": "550e8400-e29b-41d4-a716-446655440000",
      "list_id": "660e8400-e29b-41d4-a716-446655440000",
      "title": "Buy milk",
      "completed": false,
      "position": 1.0,
      "updated_at": 1703001600000
    }
  },
  "timestamp": 1703001600000,
  "device_id": "frontend-abc123",
  "sequence_number": 42
}
```

Server-originated broadcasts use `"device_id": "server"` and `"sequence_number": 0`.

#### ResyncRequired (server → client)
```json
{
  "type": "ResyncRequired",
  "missed": 5
}
```

Sent when the broadcast channel (buffer 1000) overflows and the client has fallen behind. The `missed` field indicates how many mutations were lost. On receipt, the client triggers an immediate HTTP sync to catch up. The connection stays open.

#### Ping/Pong
```json
{"type": "Ping"}
{"type": "Pong"}
```

Client sends `Ping`; server replies `Pong`.

---

## Mutation Types

All 9 mutations are **idempotent** (safe to apply multiple times).

### Wire Format

`Mutation` has no `#[serde(tag = ...)]`, so serde uses **external tagging**: each mutation is a JSON object with exactly one key, named after the variant, whose value is the payload. There is no `type` field.

```json
{"ListAdd": {"id": "<uuid>", "name": "Groceries", "created_at": 1703001600000, "updated_at": 1703001600000, "position": 1.0, "is_default": false}}
{"ListUpdateName": {"id": "<uuid>", "name": "New", "updated_at": 1703001700000}}
{"ListUpdatePosition": {"id": "<uuid>", "position": 1.5, "updated_at": 1703001700000}}
{"ListDelete": "<uuid>"}
{"ItemAdd": {"id": "<uuid>", "list_id": "<uuid>", "title": "Milk", "completed": false, "position": 1.0, "updated_at": 1703001600000}}
{"ItemUpdateTitle": {"id": "<uuid>", "list_id": "<uuid>", "title": "Oat milk", "updated_at": 1703001700000}}
{"ItemSetComplete": {"id": "<uuid>", "list_id": "<uuid>", "completed": true, "updated_at": 1703001700000}}
{"ItemUpdatePosition": {"id": "<uuid>", "list_id": "<uuid>", "position": 2.5, "updated_at": 1703001700000}}
{"ItemDelete": {"id": "<uuid>", "list_id": "<uuid>"}}
```

Note `ListDelete` is a newtype variant: its payload is a bare UUID string, not an object.

### List Mutations

| Variant | Payload |
|---------|---------|
| `ListAdd` | `List` object: `{ id, name, created_at, updated_at, position, is_default }` |
| `ListUpdateName` | `{ id, name, updated_at }` |
| `ListUpdatePosition` | `{ id, position, updated_at }` |
| `ListDelete` | bare `Uuid` string (cascades to items, writes a tombstone) |

### Item Mutations

Every item mutation carries `list_id` so the server can authorize and route it without a database lookup.

| Variant | Payload |
|---------|---------|
| `ItemAdd` | `Item` object: `{ id, list_id, title, completed, position, updated_at }` |
| `ItemUpdateTitle` | `{ id, list_id, title, updated_at }` |
| `ItemSetComplete` | `{ id, list_id, completed, updated_at }` |
| `ItemUpdatePosition` | `{ id, list_id, position, updated_at }` |
| `ItemDelete` | `{ id, list_id }` |

All update mutations carry an `updated_at` timestamp (milliseconds since Unix epoch) used for Last-Write-Wins conflict resolution. `Mutation::list_id()` returns the list's own `id` for list mutations and `list_id` for item mutations.

### Dependency Ordering

Ordering is the **client's** responsibility: `Mutation::sort_by_dependency` (shared crate) is applied to the pending queue before it is sent to `/api/sync`. The server applies mutations in the order it receives them and does not reorder. The client sort order is:

1. **ListAdd** — creates lists
2. **ListUpdateName**, **ListUpdatePosition** — updates existing lists
3. **ItemAdd** — creates items (requires parent list)
4. **ItemUpdateTitle**, **ItemSetComplete**, **ItemUpdatePosition** — updates existing items
5. **ItemDelete**, then **ListDelete** — cleanup (list deletes last; CASCADE handles items)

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
| `204` | Success (no content, e.g. DELETE, token revoke) |
| `400` | Bad request (invalid input, FK violation or tombstone during `/api/sync`, bootstrap token when tokens already exist) |
| `403` | Token missing/invalid/expired/revoked, insufficient permission (`read` on a write op), or token scoped to a different list |
| `404` | Not found (item or list) |
| `500` | Internal server error (database error; also an invalid `permission` string on `/tokens/authorized`) |

The server never returns `401`. Errors are returned as plain text.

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
| `TokenAuthenticationFailed` | No | 403: invalid, revoked, or wrong-list token |
| `SerializationError` | No | Malformed JSON |

Non-retriable mutations are moved to a `failed_mutations` signal and removed from the pending queue.
