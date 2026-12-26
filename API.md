# API Documentation

**OpenAPI Specification**: See [openapi.yaml](./openapi.yaml) for the complete API specification.

## Quick Reference

### Base URL
- **Development**: `http://localhost:3000`
- **Production**: Configure via environment variables

### Authentication

Authentication is **enforced by default** using capability tokens (`crates/backend/src/capability.rs`). There are no accounts, logins, or sessions: possession of a token is the credential.

**Passing the token.** Every protected endpoint reads the token from the `Authorization: Bearer <token>` header and nowhere else. A `?token=` query parameter is ignored, so a token can never end up in a proxy or access log via the URL. Share links carry their token in the URL fragment (`/join#<token>`), which browsers do not send to the server.

**Scope.** A token grants access to **exactly one list** (`token.list_id`) with permission `read` or `write`. There is no token that spans multiple lists and no way to enumerate lists you do not hold a token for. A `write` token includes all `read` capabilities.

**Managing access.** A `write` token is also the list's administrative credential: its holder can enumerate every token minted for the list ([`GET /api/lists/{list_id}/tokens`](#list-tokens), metadata only, never the tokens themselves) and revoke any of them by id ([`DELETE /api/lists/{list_id}/tokens/{token_id}`](#revoke-token-by-id)), including tokens they do not hold and including the token they are presenting. A token can additionally revoke itself with [`DELETE /api/tokens/revoke`](#revoke-token-self-revocation). `read` tokens cannot see or change the token set. The frontend exposes this as the **Access** panel in the list view (`crates/frontend/src/components/access_panel.rs`).

**Error bodies.** Every non-2xx response is `Content-Type: application/json` with the body `{"errcode": "<CODE>", "error": "<human-readable message>"}` (`ErrorBody` in `openapi.yaml`; produced by `capability::error_response`). Branch on `errcode`; `error` is informational and may change. The auth-related codes are:

| `errcode` | Status | Situation |
|-----------|--------|-----------|
| `TOKEN_UNKNOWN` | `403` | No token presented, malformed `Authorization` header, or the token matches no issued token |
| `TOKEN_REVOKED` | `403` | The token has been revoked |
| `TOKEN_EXPIRED` | `403` | The token's `expires_at` has passed |
| `LIST_DELETED` | `410` | The token is valid but its list has a deletion tombstone (see below) |
| `INSUFFICIENT_PERMISSION` | `403` | `read` token used on a write operation; or, on the token-management endpoints (`POST /api/lists/{list_id}/tokens/authorized`, `GET /api/lists/{list_id}/tokens`, `DELETE /api/lists/{list_id}/tokens/{token_id}`), the token is for a different list |
| `FORBIDDEN` | `403` | Token is valid but the target belongs to another list: an item in another list (`This token does not grant access to this item`) or a `/api/sync` mutation for another list (`Mutation targets list <X> but token grants access to <Y>`) |

The server never returns `401`. The full code list is in [Error Handling](#error-handling).

**Tokens outlive their list.** Deleting a list does **not** delete its tokens (`share_tokens` has no foreign key to `lists`; databases created with the old cascading schema are rebuilt on startup by `Database::detach_share_tokens_from_lists`). Instead, `ListDelete` writes a tombstone to `deleted_lists`, and `verify_token` checks that table after the token itself passes: a valid token whose list is tombstoned is answered with `410 LIST_DELETED` on every protected endpoint. This lets a client that was offline while the list was deleted tell the two outcomes apart:

- `LIST_DELETED` (`410`): the list is gone for everyone. Drop the local copy of the list (and its pending mutations, cursor and token).
- `TOKEN_REVOKED` / `TOKEN_EXPIRED` (`403`): only *this* token stopped working. Use another one for the list; without one, keep the local copy read-only. Do not delete the user's data.
- `TOKEN_UNKNOWN` (`403`): the token may still be good, since the server may be running with the wrong database. Keep the list editable and try again later.

As in Matrix, loss of membership is delivered as data (the tombstone) rather than as an opaque auth failure, and every error carries an `errcode`.

**Unauthenticated endpoints.** `GET /health`, `GET /api/versions`, `POST /api/lists` (the only unauthenticated write; see [Create List](#create-list)), and the token endpoints that verify the presented bearer token themselves (`/tokens/authorized`, `/api/tokens/revoke`, `/api/tokens/info`). `GET /api/lists/{list_id}/tokens` and `DELETE /api/lists/{list_id}/tokens/{token_id}` are ordinary protected endpoints (bearer header). The WebSocket upgrade itself is unauthenticated; auth happens in-band immediately afterwards (see [WebSocket API](#websocket-api)).

**Opt-out (not recommended).** Setting the environment variable `BOOTSTRAP_AUTH=off` on the backend disables all token checks: every request is treated as a `write` token for the nil list, and WebSocket clients skip the Auth handshake and receive every broadcast. The server logs `BOOTSTRAP_AUTH=off — authentication bypassed` at startup. This exists only to bootstrap an already-deployed instance that predates tokens; set it back to `on` once every device holds a token. The default (`BOOTSTRAP_AUTH` unset or any value other than `off`) is enforced.

### CORS

`CORS_ORIGINS` (comma-separated) is honoured via `AllowOrigin::list`. If it contains `*` the server falls back to allowing any origin and logs a warning. Default: `http://localhost:8080`.

### Server Configuration

Backend behaviour that shows up in the API is controlled by environment variables (`crates/backend/src/config.rs`):

| Variable | Default | Effect |
|----------|---------|--------|
| `BOOTSTRAP_AUTH` | `on` | `off` disables all token checks (see [Authentication](#authentication)) and removes list scoping from `/api/sync` (see [Mutation Sync](#mutation-sync)). |
| `CORS_ORIGINS` | `http://localhost:8080` | Allowed origins (see [CORS](#cors)). |
| `RATE_LIMIT_PER_MINUTE` / `RATE_LIMIT_UNAUTH_PER_MINUTE` | `600` / `60` | Per-client request budgets; `0` disables. |
| `WS_MAX_CONNECTIONS_PER_CLIENT` | `50` | WebSocket connections one client may hold open; more get `429`. `0` disables. |
| `TRUST_PROXY_HEADERS` | `off` | Use `X-Forwarded-For` to tell clients apart for the two limits above. |
| `MUTATION_RETENTION_DAYS` | `30` | Mutation-log rows older than this are pruned by compaction and the affected lists' `compaction_floor` raised, which is what makes a stale client receive `reset: true`. `0` keeps the whole log (no floor ever rises). |
| `COMPACTION_INTERVAL_SECS` | `3600` | Seconds between mutation-log compaction passes (see [Log Compaction](#log-compaction)). `0` disables compaction entirely. |

### Request Tracing

Every request receives an `X-Request-Id` header (UUID v4) for correlation. The ID is propagated to the response and included in structured log spans.

### Protocol Versioning

The sync and WebSocket message shapes are versioned by one unsigned integer, `shared::PROTOCOL_VERSION` (`crates/shared/src/lib.rs`, currently **`2`**; 2 added item notes and per-field times). It is bumped on any change to `SyncRequest`, `SyncResponse`, `Mutation` or `WsMessage`. The server announces its version in three places, and the client sends its own in two:

| Where | Direction | Field |
|-------|-----------|-------|
| [`GET /api/versions`](#versions) | server → client | `protocol` (plus the informational `server` crate version) |
| [`POST /api/sync`](#sync-mutations) | client → server | `SyncRequest.protocol` (optional; absent = `0`) |
| [`POST /api/sync`](#sync-mutations) | server → client | `SyncResponse.protocol` |
| WebSocket [`Auth`](#auth-client--server) | client → server | `protocol` (optional; absent = `0`) |
| WebSocket [`AuthAck`](#authack-server--client) | server → client | `protocol` |

`shared::check_protocol(client, server)` classifies a pair as `Compatible`, `ClientOutdated` (client < server) or `ServerOutdated` (client > server). The server serves an outdated client normally; a client newer than the server gets `400 PROTOCOL_UNSUPPORTED` from `/api/sync` (nothing is applied). The WebSocket handshake never rejects on version: a mismatch is logged (`WS client protocol differs`) and the `AuthAck` is sent anyway. Like Matrix's `GET /_matrix/client/versions`, `/api/versions` lets a client discover what it is talking to before it commits to a protocol.

#### Rolling upgrades

Frontend and backend can be deployed in either order, because each side tolerates the other being behind:

- **Server is newer** (the client sees a `protocol` greater than its own in a sync response or an `AuthAck`; `ItemStore::observe_server_protocol`): the cached WebAssembly build is stale. The client refreshes its service worker (`refresh_service_worker`), records the attempt in `sessionStorage` (`protocol_reload_attempted`) and reloads the page **once**. If, after the reload, the server is still newer, it does not loop: it leaves a persistent update banner (`UpdateBanner`, "A newer version of Grab Anything is available. Reload to keep syncing.") with a manual Reload button, while continuing to work locally.
- **Client is newer** (`/api/sync` answers `400 PROTOCOL_UNSUPPORTED`): the frontend maps this to `SyncError::ServerOutdated`, which is **retriable**. Pending mutations stay queued and the periodic sync keeps retrying until the server has been updated; the user sees "The server is being updated; changes will sync shortly."

---

## REST API Endpoints

### Health Check

```http
GET /health
```

Returns `"OK"` if server is running. No authentication.

### Versions

```http
GET /api/versions
```

**Response:**
```json
{
  "protocol": 2,
  "server": "0.1.0"
}
```

`protocol` is the wire-protocol version the server speaks (`shared::PROTOCOL_VERSION`); `server` is the backend crate's Cargo version (`CARGO_PKG_VERSION`) and is informational only. The same `protocol` value is returned in every `POST /api/sync` response and in the WebSocket `AuthAck`. No authentication. See [Protocol Versioning](#protocol-versioning).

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

Creates a new item in the token's list (not a "default" list; the target list is determined entirely by the token). Requires `write`; a `read` token gets `403 INSUFFICIENT_PERMISSION`. The server generates the item ID and assigns as `position` the order key after the list's current last item (`fractional::key_between(last, None)`; `"a0"` for an empty list — see [Order Keys](#order-keys-positions)). The resulting `ItemAdd` mutation is logged with the list's next `list_seq` and broadcast as a `Mutated` frame (`device_id: "api"`) to WebSocket clients subscribed to that list.

Optional `notes` set the item's notes. Returns `400 BAD_REQUEST` if `title` fails validation (over 1000 chars or control characters) or `notes` do (over 10,000 chars, or control characters other than newline and tab), or when the server runs with `BOOTSTRAP_AUTH=off` (no list-scoped token to pick the target list; use `/api/sync` with an `ItemAdd` instead). `410 LIST_DELETED` if the token's list has been deleted.

#### Update Item
```http
POST /api/items/{id}
Authorization: Bearer <write-token>
Content-Type: application/json

{
  "title": "Buy organic milk",
  "completed": true,
  "position": "a0V"
}
```

All fields are optional. A provided `title` always produces an `ItemUpdateTitle`; `completed`, `position` and `notes` produce `ItemSetComplete` / `ItemUpdatePosition` / `ItemUpdateNotes` only when the value actually changes. Each mutation is logged with the list's next `list_seq` and broadcast as a `Mutated` frame (`device_id: "api"`). Requires `write`. Returns `400 BAD_REQUEST` if `title` or `notes` fail validation or `position` is not a valid [order key](#order-keys-positions) (`item position is not a valid order key: "1.5"`), `404 NOT_FOUND` if the item does not exist, `403 FORBIDDEN` if it exists but belongs to a list other than the token's, `410 LIST_DELETED` if the token's list has been deleted.

#### Delete Item
```http
DELETE /api/items/{id}
Authorization: Bearer <write-token>
```

Returns `204 No Content` on success. Requires `write`. Returns `404 NOT_FOUND` if the item does not exist, `403 FORBIDDEN` if it belongs to a list other than the token's, `410 LIST_DELETED` if the token's list has been deleted.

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
  "list_id": "660e8400-e29b-41d4-a716-446655440000",
  "name": "Work Tasks",
  "position": "a1",
  "is_default": false,
  "token": "5f0c4b1e9d7a4c38a2b6e1f09c3d7a55",
  "device_id": "optional-device-id"
}
```

**No token required.** This is the only unauthenticated write in the API and is the bootstrap step for a brand-new list: the client generates a UUID and the list's first `write` token, and the server stores both in one transaction, so a list never exists without a token. `token` must be 22 to 64 characters of `A-Z a-z 0-9 - _` and must come from a cryptographic random source with at least 128 bits; the server stores only its SHA-256 hash.

Idempotent: repeating the request with the same `list_id` and `token` returns the existing list unchanged, so a client that lost the response can retry. If the ID is taken and `token` is not a valid token of that list, the answer is `409 LIST_TAKEN`. The server sets `created_at` / `updated_at`.

`name` must be at most 1000 chars with no control characters and `position` must be a valid [order key](#order-keys-positions); either failing yields `400 BAD_REQUEST`. Deleted lists cannot be resurrected: the list's own token gets `410 LIST_DELETED`, any other token `409 LIST_TAKEN`.

Creating the list applies and logs a `ListAdd` mutation, which becomes **sequence number 1** of the new list, and broadcasts it as a `Mutated` frame (`device_id: "api"`) to any WebSocket client already subscribed to that list ID.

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
        "position": "a1",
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
  "since": 41,
  "device_id": "frontend-abc123",
  "protocol": 2
}
```

Request body is `shared::SyncRequest { mutations, since: Option<i64>, device_id: Option<String>, protocol: u32 }`. `since` is the `cursor` from the previous response for this list; `null` (or absent) asks for a snapshot. `protocol` is the client's `shared::PROTOCOL_VERSION`; it is optional and clients from before versioning, which omit it, are treated as `0`.

**Response** (`shared::SyncResponse { mutations, cursor, snapshot, reset, protocol }`) — incremental case, continuing the example above (the two pushed mutations became `list_seq` 42 and 43; another device's `ItemSetComplete` became 44):
```json
{
  "mutations": [
    {
      "ItemAdd": {
        "id": "550e8400-e29b-41d4-a716-446655440000",
        "list_id": "660e8400-e29b-41d4-a716-446655440000",
        "title": "Buy milk",
        "completed": false,
        "position": "a1",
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
    },
    {
      "ItemSetComplete": {
        "id": "550e8400-e29b-41d4-a716-446655440000",
        "list_id": "660e8400-e29b-41d4-a716-446655440000",
        "completed": true,
        "updated_at": 1703001700000
      }
    }
  ],
  "cursor": 44,
  "snapshot": null,
  "reset": false,
  "protocol": 2
}
```

Snapshot case (`since` was `null`, or below the list's compaction floor — then `reset` is `true`):
```json
{
  "mutations": [],
  "cursor": 44,
  "snapshot": {
    "list": {
      "id": "660e8400-e29b-41d4-a716-446655440000",
      "name": "Groceries",
      "created_at": 1703001500000,
      "updated_at": 1703001650000,
      "position": "a0",
      "is_default": false
    },
    "items": [
      {
        "id": "550e8400-e29b-41d4-a716-446655440000",
        "list_id": "660e8400-e29b-41d4-a716-446655440000",
        "title": "Buy organic milk",
        "completed": true,
        "position": "a1",
        "updated_at": 1703001700000
      }
    ]
  },
  "reset": false,
  "protocol": 2
}
```

**Requires a `write` token, even for a pull-only sync with `"mutations": []`.** A `read` token gets `403 INSUFFICIENT_PERMISSION`.

**Protocol check.** After the token check and before any mutation is examined, the server compares the request's `protocol` with its own `PROTOCOL_VERSION` (`check_protocol`). A client whose `protocol` is **greater** than the server's gets `400 PROTOCOL_UNSUPPORTED` (`client protocol 3 is newer than server protocol 2`) and nothing is applied; the frontend treats this as retriable (`SyncError::ServerOutdated`) and waits for the server to be updated. A client whose `protocol` is lower (including `0`) is served normally. The response always carries the server's `protocol`, which is how an outdated client learns it must update — see [Rolling upgrades](#rolling-upgrades).

**Deleted lists.** If the token's list has a deletion tombstone, every sync for it — push or pull, with or without mutations — is `410 LIST_DELETED` (the token itself is still on file; see [Authentication](#authentication)). The client should drop the local list: the frontend maps `410` / `LIST_DELETED` to `SyncError::ListDeleted` and calls `forget_list`, discarding the list, its items, its pending mutations and its cursor. After a `403` with `TOKEN_REVOKED` or `TOKEN_EXPIRED` it uses the list's next best token, and without one keeps the list locally, read-only.

**Push (the request's `mutations`):**
1. **Client** dependency-orders its pending mutations with `Mutation::sort_by_dependency` (ListAdd, ListUpdate\*, ItemAdd, ItemUpdate\*, then deletes) and sends them with `since` and `device_id`.
2. For each mutation, **in the order received** (the server never reorders): the server validates it with `Mutation::validate` (text at most 1000 chars with no control characters other than tab; `position` a valid [order key](#order-keys-positions)) — failure is `400 BAD_REQUEST` with the message; checks that `list_id()` equals the token's list — mismatch is `403 FORBIDDEN` (`Mutation targets list <X> but token grants access to <Y>`); applies it; appends it to the `mutations` table with the list's next per-list sequence number **`list_seq`** (plus the request's `device_id` and the array index as `sequence_number`); and broadcasts it as a WebSocket `Mutated` frame carrying that `seq`. If a mutation fails to apply (foreign-key violation, resurrecting a tombstoned list, etc.) the request stops and returns `400 BAD_REQUEST` with the error text; mutations earlier in the array stay applied and logged. An item mutation (another `ItemDelete` included) whose item was already deleted from the same list (`deleted_items`, kept as long as the list) is not a failure: it is skipped, with no `list_seq`, log entry or broadcast, and the rest of the array goes on.
3. Pushed mutations are applied **before** the pull, so they are included in the returned range and in `cursor`. **The caller's own mutations are not filtered out** by `device_id`; `device_id` is recorded for audit only (defaulting to `unknown` when absent). Mutations are idempotent, so re-applying them is harmless.

**Pull (the response):** every applied mutation carries a per-list sequence number `list_seq` (1, 2, 3, … per list, never reused). `cursor` is the highest `list_seq` the response covers and is what the client stores and sends back as `since` next time. With `floor` = the list's `compaction_floor`:

| `since` | `mutations` | `cursor` | `snapshot` | `reset` |
|---------|-------------|----------|------------|---------|
| `null` | `[]` | the list's current highest `list_seq` | `{ list, items }` (items sorted by `position`) | `false` |
| `>= floor` | log entries with `list_seq > since`, oldest first | last returned `list_seq`, or `since` if nothing new | `null` | `false` |
| `< floor` | `[]` | the list's current highest `list_seq` | `{ list, items }` | `true` |

After what the table lists, `mutations` also carries one `ItemDelete` for each mutation skipped because its item was already deleted, also beside a snapshot. These have no `list_seq` and do not affect `cursor`; they are there because the client may still hold the item with a `since` past its deletion.

On `reset: true` the client must **replace** its local state for the list with the snapshot rather than merge; on an initial snapshot (`since: null`) merging with LWW is fine. On an incremental response the client applies the mutations with last-write-wins on `updated_at`. If the list row no longer exists when a snapshot is needed and it has no tombstone, the response is `404 NOT_FOUND` (a tombstoned list is `410 LIST_DELETED` before the sync body is examined).

**`BOOTSTRAP_AUTH=off`:** there is no list scope. `since` / `cursor` are global mutation-log **row ids** (`null` is treated as `0`), `mutations` contains every list's log entries with row id `> since`, and no snapshot is ever produced (`snapshot: null`, `reset: false`).

The `device_id` is a stable per-browser identifier stored in `localStorage`. It appears in the mutation audit log and as `device_id` in the WebSocket `Mutated` frames broadcast for the request's mutations.

#### Log Compaction

The server compacts the `mutations` table in a background task (`db::compact`) every `COMPACTION_INTERVAL_SECS` (default `3600`; `0` disables compaction). Each pass applies three rules:

1. **Superseded updates.** `ItemUpdateTitle`, `ItemSetComplete`, `ItemUpdatePosition`, `ItemUpdateNotes`, `ListUpdateName` and `ListUpdatePosition` rows older than **10 minutes** are dropped when a row of the same type for the same target beats them; the one with the latest `updated_at` (the first logged, on a tie) is kept.
2. **Deleted targets.** Rows older than 10 minutes that operate on an item or list which has since been deleted are dropped; the `ItemDelete` / `ListDelete` tombstone row itself is kept (until rule 3; `deleted_items` remembers the deletion after that).
3. **Retention.** Rows older than `MUTATION_RETENTION_DAYS` (default `30`; `0` keeps everything) are dropped, and each affected list's `compaction_floor` is raised to the highest `list_seq` removed. A client whose `since` is below that floor gets a snapshot with `reset: true` on its next sync.

Rules 1 and 2 leave holes in `list_seq` within the retained history; that is expected and does not affect `cursor` semantics (sequence numbers are never reused). Only rule 3 raises the floor and therefore only rule 3 can trigger a `reset`.

---

### Capability Tokens

#### Create Token (authenticated)
```http
POST /api/lists/{list_id}/tokens/authorized
Authorization: Bearer {existing_write_token}
Content-Type: application/json

{
  "permission": "read",
  "device_id": "optional-device-id",
  "expires_at": null
}
```

Mints an additional token for the list. Requires an existing **write** token **for that same list**, passed as the bearer header. `403 TOKEN_UNKNOWN` / `TOKEN_REVOKED` / `TOKEN_EXPIRED` if the token is not valid; `403 INSUFFICIENT_PERMISSION` if it is read-only **or belongs to a different list** than `{list_id}`; `410 LIST_DELETED` if its list has been deleted. An invalid `permission` in the body is `500 INTERNAL_ERROR`.

#### Get Token Info
```http
GET /api/tokens/info
Authorization: Bearer {token}
```

Returns `list_id`, `list_name`, `permission`, `created_at`, `expires_at` for the given token. Works with `read` or `write` tokens. `403` (`TOKEN_UNKNOWN`, `TOKEN_REVOKED`, `TOKEN_EXPIRED`) if the token is not valid; `410 LIST_DELETED` if the list has been deleted or its row is otherwise gone.

#### List Tokens
```http
GET /api/lists/{list_id}/tokens
Authorization: Bearer {write_token_for_this_list}
```

Returns every token ever minted for the list, **newest first**, as an array of `TokenSummary` (`crates/backend/src/models.rs`):

```json
[
  {
    "id": 7,
    "permission": "read",
    "created_at": 1703088000000,
    "expires_at": null,
    "revoked_at": null,
    "created_by_device_id": "phone-9f2a",
    "is_current": false
  },
  {
    "id": 3,
    "permission": "write",
    "created_at": 1703001600000,
    "expires_at": null,
    "revoked_at": null,
    "created_by_device_id": "frontend-abc123",
    "is_current": true
  },
  {
    "id": 2,
    "permission": "read",
    "created_at": 1702999000000,
    "expires_at": null,
    "revoked_at": 1703050000000,
    "created_by_device_id": null,
    "is_current": false
  }
]
```

| Field | Type | Meaning |
|-------|------|---------|
| `id` | integer | Server-assigned token id; use it as `{token_id}` in [Revoke Token by ID](#revoke-token-by-id) |
| `permission` | `"read"` \| `"write"` | Access level the token grants |
| `created_at` | int64 ms | When the token was minted |
| `expires_at` | int64 ms or `null` | Expiry; `null` = never. When minting, a value in the past is rejected with `400 BAD_REQUEST` |
| `revoked_at` | int64 ms or `null` | When it was revoked; `null` while live. Revoked and expired tokens **are** included |
| `created_by_device_id` | string or `null` | The `device_id` supplied at mint time |
| `is_current` | boolean | `true` on the row matching the token making this request (`capability::token_matches`) |

The response is **metadata only**: the raw token and its SHA-256 hash are never returned, so listing tokens does not let you impersonate them.

The frontend's one-click **Share** button on the dashboard mints a write link that expires after seven days; the list's **Access** panel lets you choose read or write and a lifetime of one hour, one day, seven days, thirty days, or never.

Requires a **write** token **for `{list_id}`**, passed as the bearer header. `403 INSUFFICIENT_PERMISSION` for a `read` token or for a write token of a different list; `403 TOKEN_UNKNOWN` / `TOKEN_REVOKED` / `TOKEN_EXPIRED` if the token is not valid; `410 LIST_DELETED` if the list has been deleted.

#### Revoke Token by ID
```http
DELETE /api/lists/{list_id}/tokens/{token_id}
Authorization: Bearer {write_token_for_this_list}
```

Revokes the token with id `{token_id}` (from [List Tokens](#list-tokens)). Requires a **write** token **for `{list_id}`** (bearer header); `403 INSUFFICIENT_PERMISSION` for a `read` token or a write token of another list; `403 TOKEN_UNKNOWN` / `TOKEN_REVOKED` / `TOKEN_EXPIRED` if the presenting token is not valid; `410 LIST_DELETED` if the list has been deleted.

- `204` on success, and **also `204` if the token was already revoked** (idempotent; `capability::revoke_token_by_id` returns whether anything changed, which is only logged).
- `404 NOT_FOUND` if no token with that id belongs to `{list_id}` (ids of other lists' tokens are `404`, not `403`).

Revoking the presenting token itself is allowed. The frontend then marks the list revoked locally (`ItemStore::revoke_token_by_id` with `is_current`) and keeps a read-only copy, exactly as if another device had revoked it. Revocation is immediate and permanent: the revoked token's next request is `403 TOKEN_REVOKED`, and its holder keeps a read-only local copy of the list (see [Authentication](#authentication)).

#### Revoke Token (self-revocation)
```http
DELETE /api/tokens/revoke
Authorization: Bearer {token_to_revoke}
```

Revokes the token passed as the bearer header (self-revocation, e.g. "sign out" or key rotation). The token must itself be a valid **write** token; a `read` token cannot be revoked through this endpoint and gets `403 INSUFFICIENT_PERMISSION`; a token whose list has been deleted gets `410 LIST_DELETED`. Returns `204` on success. Revocation is immediate and permanent. To revoke a token you do not hold, use [Revoke Token by ID](#revoke-token-by-id).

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
2. Client sends a text frame with one or more raw (un-hashed) capability tokens and its `PROTOCOL_VERSION`:
   ```json
   {"type": "Auth", "tokens": ["Zm9vYmFyYmF6cXV4MTIzNDU2", "..."], "protocol": 2}
   ```
   `protocol` is optional; a client from before versioning omits it and is treated as `0`. Any other frames received during the window are ignored.
3. Server verifies each token. Invalid, expired, or revoked tokens are skipped (logged server-side); the `list_id` of each valid token is added to the connection's subscription set.
4. Server replies:
   ```json
   {"type": "AuthAck", "subscribed_lists": ["660e8400-e29b-41d4-a716-446655440000"], "protocol": 2}
   ```
   `subscribed_lists` may be empty if no token verified; the connection stays open but receives and accepts nothing. `protocol` is the server's `PROTOCOL_VERSION`. If it differs from the client's the server logs a warning (`WS client protocol differs`) but still acks; the WebSocket never rejects on version. The client compares `AuthAck.protocol` with its own and, when the server is newer, updates itself (see [Rolling upgrades](#rolling-upgrades)).
5. If no `Auth` frame arrives within 5 s, or the client closes first, the server closes the socket.

After the handshake the server **only forwards `Mutated` broadcasts** whose `list_id` is in the subscription set, and **only accepts inbound `Mutate` frames** whose mutation `list_id()` is in the set. Mutations for other lists are dropped with a server-side warning; no error frame is sent. Mutations that fail `Mutation::validate` (text too long, control characters, invalid order key) and applying failures (e.g. tombstoned list) are likewise logged, not reported. A mutation of an already deleted item is skipped silently; the client's next `/api/sync` settles it. Both `read` and `write` tokens subscribe to broadcasts; an inbound mutation needs a `write` token for its list and is otherwise dropped the same way.

### Message Types

All WebSocket messages are **internally tagged** with a `type` property (`#[serde(tag = "type")]` on `WsMessage`). Note this differs from `Mutation`, which is externally tagged.

#### Auth (client → server)
```json
{"type": "Auth", "tokens": ["<raw token>", "<raw token>"], "protocol": 2}
```
`protocol` (u32) is the client's `shared::PROTOCOL_VERSION`; optional, `0` when absent.

#### AuthAck (server → client)
```json
{"type": "AuthAck", "subscribed_lists": ["<list uuid>", "<list uuid>"], "protocol": 2}
```
`protocol` (u32) is the server's `shared::PROTOCOL_VERSION`; always present.

#### Mutate (client → server)
```json
{
  "type": "Mutate",
  "mutation": {
    "ItemAdd": {
      "id": "550e8400-e29b-41d4-a716-446655440000",
      "list_id": "660e8400-e29b-41d4-a716-446655440000",
      "title": "Buy milk",
      "completed": false,
      "position": "a0",
      "updated_at": 1703001600000
    }
  },
  "device_id": "frontend-abc123"
}
```

Asks the server to apply `mutation`. The server validates it, checks the list is in the connection's subscription set, applies and logs it with the list's next `list_seq`, and broadcasts a `Mutated` frame to every subscriber of the list — **including the sender**. Nothing is sent back on failure. (`UnifiedMutation` no longer exists.)

#### Mutated (server → clients)
```json
{
  "type": "Mutated",
  "mutation": {
    "ItemAdd": {
      "id": "550e8400-e29b-41d4-a716-446655440000",
      "list_id": "660e8400-e29b-41d4-a716-446655440000",
      "title": "Buy milk",
      "completed": false,
      "position": "a0",
      "updated_at": 1703001600000
    }
  },
  "seq": 42,
  "device_id": "frontend-abc123"
}
```

Sent for every applied mutation regardless of origin (WebSocket `Mutate`, `POST /api/sync`, or the REST endpoints). `seq` is the mutation's per-list `list_seq` — the same numbering as `POST /api/sync`'s `cursor`. `device_id` is the originator's: the `Mutate` frame's value, the sync request's `device_id` (`unknown` if it sent none), or `"api"` for mutations made through `POST /api/lists`, `POST /api/items`, `POST /api/items/{id}` and `DELETE /api/items/{id}`.

**Cursor handling on the client** (`store.rs`): for a list it holds a cursor for, the client advances the cursor when `seq == cursor + 1`, treats `seq <= cursor` as already covered, and treats any other `seq` as a **gap** — it then falls back to `POST /api/sync` with its current cursor as `since`. For a list with no cursor yet the mutation is applied and the first sync establishes the cursor.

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
{"ListAdd": {"id": "<uuid>", "name": "Groceries", "created_at": 1703001600000, "updated_at": 1703001600000, "position": "a0", "is_default": false}}
{"ListUpdateName": {"id": "<uuid>", "name": "New", "updated_at": 1703001700000}}
{"ListUpdatePosition": {"id": "<uuid>", "position": "a0V", "updated_at": 1703001700000}}
{"ListDelete": "<uuid>"}
{"ItemAdd": {"id": "<uuid>", "list_id": "<uuid>", "title": "Milk", "completed": false, "position": "a0", "updated_at": 1703001600000}}
{"ItemUpdateTitle": {"id": "<uuid>", "list_id": "<uuid>", "title": "Oat milk", "updated_at": 1703001700000}}
{"ItemSetComplete": {"id": "<uuid>", "list_id": "<uuid>", "completed": true, "updated_at": 1703001700000}}
{"ItemUpdatePosition": {"id": "<uuid>", "list_id": "<uuid>", "position": "a1V", "updated_at": 1703001700000}}
{"ItemUpdateNotes": {"id": "<uuid>", "list_id": "<uuid>", "notes": "2 litres\nsemi-skimmed", "updated_at": 1703001700000}}
{"ItemDelete": {"id": "<uuid>", "list_id": "<uuid>"}}
```

Note `ListDelete` is a newtype variant: its payload is a bare UUID string, not an object.

### Validation

`Mutation::validate` (shared crate) is applied to every inbound mutation: text fields (`name`, `title`) are at most 1000 chars and may contain no control characters other than tab; `notes` are at most 10,000 chars and may contain no control characters other than newline and tab; `position` fields must be valid order keys. `POST /api/sync` rejects a failing mutation with `400` and the message (e.g. `item position is not a valid order key: "1.0"`); the WebSocket path silently ignores the frame. The REST endpoints apply the same checks to their request bodies (`400`).

### Order Keys (Positions)

Every `position` — `Item.position`, `List.position`, `ItemUpdatePosition.position`, `ListUpdatePosition.position`, `CreateListRequest.position`, `UpdateItemRequest.position` — is a **string**, not a number. It is a fractional-index order key produced by `shared::fractional::key_between(a, b)` (the rocicorp fractional-indexing algorithm):

- Keys are ASCII strings over the base-62 digit set `0-9A-Za-z` and are compared **bytewise** (`a.position.cmp(&b.position)`); the leading letter fixes the length of the integer part, the rest is the fractional part, which may not end in `0`.
- `key_between(a, b)` always yields a key strictly between `a` and `b` (`None` = unbounded end), so an item can be inserted between any two neighbours without renumbering anything. Reordering emits a single `ItemUpdatePosition` / `ListUpdatePosition` with the new key.
- Examples: `key_between(None, None)` = `"a0"` (first key of an empty list); `key_between("a0", None)` = `"a1"`; `key_between("a0", "a1")` = `"a0V"`; `key_between(None, "a0")` = `"Zz"`; `key_between("a0V", "a1")` = `"a0l"`.
- Invalid keys (`""`, `"1.0"`, `"a00"`, non-ASCII, …) fail `shared::validate_position` and are rejected with `400` (`<field> is not a valid order key: "1.0"`).

Numbers are never accepted: `"position": 1.0` is a deserialization error, `"position": "1.0"` fails validation.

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
| `ItemAdd` | `Item` object: `{ id, list_id, title, completed, position, notes, updated_at, field_times: { title, completed, notes, position } }`. `notes` defaults to empty and `field_times` to `updated_at` for every field |
| `ItemUpdateTitle` | `{ id, list_id, title, updated_at }` |
| `ItemSetComplete` | `{ id, list_id, completed, updated_at }` |
| `ItemUpdatePosition` | `{ id, list_id, position, updated_at }` |
| `ItemUpdateNotes` | `{ id, list_id, notes, updated_at }` |
| `ItemDelete` | `{ id, list_id }`. Final: any later mutation of the same `id` in the same list is skipped, even if the item did not exist yet when it was deleted |

All update mutations carry an `updated_at` timestamp (milliseconds since Unix epoch) used for Last-Write-Wins conflict resolution. The server and the client apply the same rule: an update takes effect only if its `updated_at` is strictly newer than the last write to the same item field (`field_times`), or than the list's `updated_at` for a list (ties keep the current value). Edits to different fields of one item therefore never overwrite each other. A stale update is still logged and broadcast so every peer resolves it the same way, but it never changes the state a snapshot is built from. `Mutation::list_id()` returns the list's own `id` for list mutations and `list_id` for item mutations.

### Dependency Ordering

Ordering is the **client's** responsibility: `Mutation::sort_by_dependency` (shared crate) is applied to the pending queue before it is sent to `/api/sync`. The server applies mutations in the order it receives them and does not reorder. The client sort order is:

1. **ListAdd** — creates lists
2. **ListUpdateName**, **ListUpdatePosition** — updates existing lists
3. **ItemAdd** — creates items (requires parent list)
4. **ItemUpdateTitle**, **ItemSetComplete**, **ItemUpdatePosition**, **ItemUpdateNotes** — updates existing items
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

Success is `200` (JSON body) or `204` (no body: item delete, token revoke). Every other response is `Content-Type: application/json` with the body `{"errcode": "<CODE>", "error": "<message>"}`. `errcode` is stable and is what clients should branch on; `error` is a human-readable message that may change.

| `errcode` | Status | Meaning |
|-----------|--------|---------|
| `TOKEN_UNKNOWN` | `403` | No token presented, malformed `Authorization` header, or the token matches no issued token |
| `TOKEN_REVOKED` | `403` | The token has been revoked |
| `TOKEN_EXPIRED` | `403` | The token's `expires_at` has passed |
| `LIST_DELETED` | `410` | The token is valid but its list has been deleted (tombstoned); also `GET /api/tokens/info` when the list row is gone. Clients should drop the list locally |
| `INSUFFICIENT_PERMISSION` | `403` | `read` token on a write operation; or a token for a different list on the token-management endpoints (`POST /api/lists/{list_id}/tokens/authorized`, `GET /api/lists/{list_id}/tokens`, `DELETE /api/lists/{list_id}/tokens/{token_id}`) |
| `FORBIDDEN` | `403` | Token is valid but the target belongs to another list: an item in another list, or a `/api/sync` mutation whose `list_id` is not the token's |
| `BAD_REQUEST` | `400` | Invalid text or order key; FK violation or tombstone during `/api/sync`; `POST /api/items` with `BOOTSTRAP_AUTH=off`; malformed `token` on `POST /api/lists` |
| `LIST_TAKEN` | `409` | `POST /api/lists` for a list ID that is already in use, with a token that is not one of that list's |
| `PROTOCOL_UNSUPPORTED` | `400` | `POST /api/sync` with a `protocol` newer than the server's `PROTOCOL_VERSION`; nothing is applied. Retriable: the client waits for the server to be updated (see [Rolling upgrades](#rolling-upgrades)) |
| `NOT_FOUND` | `404` | Item or list does not exist (`/api/sync` when a snapshot is needed but the un-tombstoned list row is gone); `DELETE /api/lists/{list_id}/tokens/{token_id}` when no token with that id belongs to the list |
| `DATABASE_ERROR` | `500` | Database error |
| `INTERNAL_ERROR` | `500` | Other server-side failure, including an invalid `permission` string on `/tokens/authorized` |

The server never returns `401`. `AuthError` (`capability.rs`) produces the first six codes; `ApiError` (`handlers.rs`) produces the rest and wraps `AuthError` unchanged.

---

## Sync Error Classification

The frontend classifies sync errors for retry logic:

| Error Type | Retriable | Examples |
|------------|-----------|----------|
| `Network` | Yes | Connection refused, DNS failure |
| `ServerError` | Yes | 500, 502, 503 |
| `ClientError` (408, 429) | Yes | Timeout, rate limited |
| `ServerOutdated` | Yes | 400 `errcode: PROTOCOL_UNSUPPORTED`; this client speaks a newer protocol than the server — mutations stay queued until the server is updated |
| `ClientError` (other) | No | 403 `FORBIDDEN`, 400 Bad Request (any `errcode` other than `PROTOCOL_UNSUPPORTED`) |
| `ForeignKeyViolation` | No | Item references nonexistent list |
| `TokenNotRecognised` | Yes | 403: `TOKEN_UNKNOWN`, or no `errcode`; mutations stay queued |
| `TokenAuthenticationFailed` | No | 403: `TOKEN_REVOKED`, `TOKEN_EXPIRED`; the list's next best token takes over, and without one the list is kept locally, read-only |
| `ReadOnly` | No | 403: `INSUFFICIENT_PERMISSION` |
| `ListDeleted` | No | 410 or `errcode: LIST_DELETED`; the list is dropped locally (`forget_list`) |
| `SerializationError` | No | Malformed JSON |

Non-retriable mutations are moved to a `failed_mutations` signal and removed from the pending queue.
