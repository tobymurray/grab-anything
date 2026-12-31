# HTTP and WebSocket API

For anyone changing how the frontend and backend talk, or calling the backend from a script.
This document covers behaviour. The exact shapes are the Rust types themselves:

- `crates/shared/src/lib.rs`: `Mutation`, `Item`, `List`, `SyncRequest`, `SyncResponse`,
  `WsMessage`, `CreateListRequest`, and the length limits.
- `crates/backend/src/models.rs`: the other request and response bodies.
- `crates/backend/src/router.rs`: the routes and the body size limits.

Times are milliseconds since the Unix epoch. Ids are UUIDs, except token ids, which are integers.
Every response has an `X-Request-Id`, which also appears in the server's log.

## Authentication

A request carries a capability token as `Authorization: Bearer <token>`. It is never read from
the URL. A token gives `read` or `write` on exactly one list; `write` includes `read`. No
endpoint lists all lists. [SECURITY.md](./SECURITY.md) describes the model and its limits.

| Endpoint | Token | Does |
|----------|-------|------|
| `GET /health` | none | Answers `OK` while the process runs; it does not check the database |
| `GET /api/versions` | none | `protocol`, `server` (crate version), `commit` (null unless built by CI) |
| `POST /api/lists` | none | Creates a list together with its first token |
| `GET /api/lists` | read | An array holding the token's list |
| `GET /api/items` | read | The list's items |
| `POST /api/items` | write | Adds an item at the end of the list |
| `POST /api/items/{id}` | write | Changes the fields that are present |
| `DELETE /api/items/{id}` | write | Deletes an item |
| `POST /api/sync` | read, or write to send changes | See [Sync](#sync) |
| `GET /api/ws` | sent after connecting | See [WebSocket](#websocket) |
| `GET /api/tokens/info` | read | Which list the token opens, and with what access |
| `POST /api/lists/{list_id}/tokens/authorized` | write | Creates another token |
| `GET /api/lists/{list_id}/tokens` | write | Every token of the list, revoked and expired ones included |
| `DELETE /api/lists/{list_id}/tokens/{token_id}` | write | Revokes a token, even the one presented |
| `DELETE /api/tokens/revoke` | write | Revokes the token presented |

The frontend uses `POST /api/lists`, `/api/sync`, `/api/ws` and the token endpoints except
`/api/tokens/revoke`. A deploy waits for its commit in `/api/versions`. The item endpoints and
`GET /api/lists` are for scripts and tests; changes made through the item endpoints are logged and
broadcast like any other, with `device_id` `"api"`.

### Creating a list

The client chooses the list's id and generates its first write token. The token must come from a
cryptographic random source with at least 128 bits; `shared::validate_new_token` can only check
its length and characters. List and token are stored in one transaction, so a list never exists
without a token.

Repeating the request with the same id and token returns the existing list, so a client that lost
the response can retry. The same id with any other token gets `LIST_TAKEN`, except with
`BOOTSTRAP_AUTH=off`, where it returns the existing list too, without storing the token. A deleted
list cannot be created again.

Send `is_default` as `false`, as the frontend does. The server holds at most one default list, which
cannot be deleted, and answers a second one with 200 **without storing it**.

### Managing tokens

`tokens/authorized` returns the raw token once; the server keeps only a hash. `expires_at` is
optional and must be in the future. Listing tokens returns metadata only, with `is_current` on
the token that made the request. Revoking a token by its id succeeds even if it already was
revoked. A token id that belongs to another list is `NOT_FOUND`.

## Errors

The handlers answer an error with `{"errcode": "...", "error": "..."}`. Branch on `errcode`;
`error` is for people and may change. The server never sends `401`.

| `errcode` | Status | Meaning, and what a client should do |
|-----------|--------|--------------------------------------|
| `TOKEN_UNKNOWN` | 403 | No token, or not one in the server's database. That may be the wrong database, so keep the list editable and retry later |
| `TOKEN_REVOKED` | 403 | This token is finished, the list still exists: use another token for it, or without one keep the local copy read-only |
| `TOKEN_EXPIRED` | 403 | As for `TOKEN_REVOKED` |
| `LIST_DELETED` | 410 | The list is gone for everyone: drop the local copy |
| `INSUFFICIENT_PERMISSION` | 403 | A read token on a write, or a token of another list on the token endpoints |
| `FORBIDDEN` | 403 | The item or mutation belongs to another list than the token |
| `BAD_REQUEST` | 400 | Failed validation, or a change that can never be applied: do not send it again |
| `PROTOCOL_UNSUPPORTED` | 400 | The client is newer than the server: keep the changes and retry later |
| `LIST_TAKEN` | 409 | The list id is in use with a different token |
| `NOT_FOUND` | 404 | No such item, list or token. Also the answer to a `ListDelete` sent with `since` null: it was applied, but there is nothing left to take a snapshot of |
| `DATABASE_ERROR`, `INTERNAL_ERROR` | 500 | Retry |

A deleted list keeps its tokens so that a device that was away can tell "deleted" from "access
withdrawn".

**An error without an `errcode` says nothing about the changes sent, whatever its status**: keep
them and retry. It may come from something in front of the server. So may a success whose body is not
the expected one. What the frontend does with each error is `sync_core::Refusal::from_http`.

Requests that our server refuses before a handler runs also have a plain-text or empty body and no
`errcode`:
unparseable JSON or ids (400, 415, 422), a body over the limit (413), an unknown route or method
(404, 405), and a rate or connection limit (429, with `Retry-After`).

## Mutations

Every change is a `Mutation`. Its JSON is an object with one key, the variant's name. `ListDelete`
holds a bare id; every other variant holds an object. `ItemSet` and `ListSet` change one field
(`ItemField`, `ListField`):

```json
{"ItemSet": {"id": "<uuid>", "list_id": "<uuid>", "field": {"Title": "Oat milk"}, "updated_at": 1703001700000}}
{"ListDelete": "<uuid>"}
```

- **Applying one twice changes nothing.** Adds are skipped if the id exists, and updates set a
  value.
- **Deleting an item is final.** The server skips any later mutation of that id in that list, even
  if the item had not been added yet when it was deleted. A skipped mutation is not an error, and
  is neither logged nor broadcast.
- **Last write wins.** An update applies only if its `updated_at` is strictly later than the
  last write to that field of the item, or to the list as a whole. A tie keeps the current
  value. An update that loses is still logged and broadcast; every device ignores it the same way.
- **Order matters.** The server applies mutations in the order received and never reorders. An
  `ItemAdd` before its list's `ListAdd` fails, so clients sort with
  `Mutation::sort_by_dependency`.
- **Validation** is `Mutation::validate`. Text has a maximum length and no control characters
  except tab, and in notes newline.
- **A `device_id`** is at most `shared::MAX_DEVICE_ID_LEN` bytes, wherever it is sent.
- **A `position` is a string**, an order key from `shared::fractional`: compared byte by byte, with
  a new key always available between two others. Numbers are rejected. Two devices can choose the
  same one; sort by position and then by id, so that all show the same order.

## Sync

`POST /api/sync` sends one list's changes and returns what the client has not seen.

1. If the request has any mutation and the token is read-only, nothing is applied
   (`INSUFFICIENT_PERMISSION`). If `protocol` is newer than the server's, nothing is applied
   (`PROTOCOL_UNSUPPORTED`).
2. Each mutation is validated, checked to be for the token's list, applied, logged and
   broadcast. **The first failure ends the request with an error, and the mutations before it
   stay applied.** The error does not say which one failed: after a `BAD_REQUEST` or `FORBIDDEN` the
   frontend sends half as many at a time until it has found it, and gives up only that one. After a
   413 it also halves them, but gives up none.
3. The response covers everything after `since`, including the mutations just sent. For each
   mutation that was skipped because its item is deleted, `mutations` ends with an `ItemDelete`,
   also next to a `snapshot`. The client may still hold the item although its cursor is past the
   deletion. These extra entries do not count towards `cursor`.

Each logged mutation gets the next sequence number of its list. `cursor` is the highest one the
response covers; send it back as `since`. A number is never reused, but there can be gaps.

| `since` | Response |
|---------|----------|
| `null` | A `snapshot` of the list, with `reset` false |
| Within the retained history | The `mutations` after `since`, oldest first |
| Older than the retained history, or ahead of the server's | A `snapshot` with `reset` true |

The frontend handles both kinds of snapshot alike: it merges by last write wins and drops items the
snapshot lacks, except those whose `ItemAdd` it has not sent yet. A read-only list is replaced
whole. `since` is ahead of the server's numbering only after the server's database went back in
time.

With `BOOTSTRAP_AUTH=off` there is no token to name a list: `since` and `cursor` count over all
lists together, and there is never a `snapshot`: `since` null returns the current state as `ListAdd`
and `ItemAdd` mutations, followed by every logged change that is not an add. `GET /api/lists` and
`GET /api/items` then return everything, and `POST /api/items` is refused. A WebSocket gets every
change without sending `Auth`, and no `AuthAck`. `tokens/authorized`, `/api/tokens/info` and
`/api/tokens/revoke` still need a valid token.

### Retained history

`Database::compact` shrinks the log in the background:

1. An update that lost to another update of the same field is dropped once it is
   `COMPACT_AFTER_MS` old. So is any change to an item or list that has since been deleted; the
   deletion itself stays. An update logged before its item's add changed nothing, so none after
   the add has lost to it.
2. Everything older than `MUTATION_RETENTION_DAYS` is dropped, and the list's `compaction_floor`
   is raised. Of the two, only this one can cause a `reset`. Deleted items are still remembered,
   in the table `deleted_items`, for as long as their list exists.

## WebSocket

`GET /api/ws` carries changes as they happen. Messages are JSON text with a `type` field
(`WsMessage`), unlike mutations.

1. The client connects and sends `Auth` with all its tokens and its protocol version. The server
   closes a connection that has not sent `Auth` within `AppState::ws_auth_timeout`.
2. The server answers `AuthAck` with the lists it accepted. Bad tokens are skipped, so the list
   can be empty. If it cannot check them, it closes the connection instead.
3. The client sends `Mutate`. The server applies it if the client gave a write token for the
   list, and sends `Mutated` with its sequence number (`seq`) to every subscriber, the sender
   included. **A refused or skipped `Mutate` gets no answer.** The client keeps a change queued
   until it comes back, and its next `/api/sync` settles the rest.

`Mutated` is sent for every applied change, whichever way it reached the server. A `seq`
more than one past the client's cursor means it missed something and should call `/api/sync`; a
lower one it already has.
`ResyncRequired` says the same: the client fell too far behind the broadcast.

Tokens are checked again on each use. Once a token is revoked or expires, its mutations are
ignored, and at the list's next change the server closes the socket.

Connections that go silent for `AppState::ws_idle_timeout`, protocol-level pings unanswered, are
closed. `Ping` gets a `Pong`; the frontend does not send it.

## Protocol version

`shared::PROTOCOL_VERSION` must go up with any change to the messages above. Client and server
tell each other theirs in `/api/sync` and in `Auth` and `AuthAck`, so either can be deployed
first:

- **Newer server**: it does not refuse the old client, but a mutation in a shape it no longer knows
  fails to parse (422). That client refreshes its service worker,
  reloads once, and if that did not help shows a banner asking the user to reload.
- **Newer client**: `/api/sync` answers `PROTOCOL_UNSUPPORTED` and the client keeps its changes
  queued. The WebSocket only logs the difference.
