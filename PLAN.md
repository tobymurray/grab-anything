# Implementation Plan

Ordered work items to take grab-anything from late prototype to beta-ready. Each task is scoped to a single commit. Work top to bottom — later tasks may depend on earlier ones.

## Phase 1: Fix correctness bugs

These are bugs that cause wrong behavior or data loss today.

### ~~1.1 Fix SortableJS position calculation for multi-list~~ ✓ done (ef8f535)

Extracted `calculate_reorder_position()` to `shared/src/lib.rs`. Component
now filters items to current list_id + active display mode and sorts by
position before passing the slice to the function. 8 tests added to shared,
including `test_reorder_unfiltered_items_returns_item_from_wrong_list`
(documents the bug) and `test_reorder_filtered_items_returns_item_from_current_list`
(validates the fix). Also fixed pre-existing broken tests that used
`Uuid::new_v4()` — replaced with `Uuid::now_v7()` throughout.

### ~~1.2 Fix server mutation dedup bug in apply_server_mutations~~ ✓ done

Extracted dedup logic into `shared::dedup_item_mutations()`. Old code used `None`
as the HashMap key for all non-add/non-position mutations, so any two such
mutations in one batch (e.g. `ItemUpdateTitle` for item A + `ItemSetComplete` for
item B) collapsed to one. Fix uses `(mutation_type, target_id)` as the key so
different mutation types for different items are treated as distinct entries.
`store.rs::apply_server_mutations` now calls the shared function.
7 tests added to the shared crate, 3 of which reproduce the bug and drove the fix.

### ~~1.3 Fix add_item position scoping~~ ✓ done

Extracted position logic into `shared::next_item_position(items, list_id)`.
The old code folded over all items regardless of list; a high-positioned item
in list A would inflate positions assigned to new items in list B.  Fix adds
`.filter(|i| i.list_id == list_id)` before the fold.  `store.rs::add_item`
now calls the shared function.  4 tests added to the shared crate, 2 of which
reproduce the bug (wrong value, empty-list cross-contamination).

### ~~1.4 Fix memory leak in ApiError::BadRequest~~ ✓ done

`into_response` unified all match arms into `(StatusCode, &str)`, forcing
`msg.leak()` on the `BadRequest` arm to coerce `String` → `&'static str`.
Fix: each arm now calls `.into_response()` directly, letting the `BadRequest`
arm use `(StatusCode::BAD_REQUEST, msg)` with the owned `String` (no leak).
4 handler unit tests added covering status codes and body content for all
three error variants.

### ~~1.5 Enable SQLite foreign key enforcement~~ ✓ done

SQLx 0.8 sets `PRAGMA foreign_keys = ON` by default via `SqliteConnectOptions`,
so FK constraints were already active.  The fix makes the intent explicit:
`Database::new()` now constructs `SqliteConnectOptions::from_str(url)?
.foreign_keys(true)` and passes it to `connect_with()` instead of using the
implicit `.connect(url)`.  This documents the requirement in code and guards
against a future library-default change silently breaking cascade deletes.

2 raw-SQL tests added to `db::tests`:
- `test_fk_enforcement_rejects_orphan_item_insert` — direct INSERT with missing
  list_id must fail with a FK violation (would pass silently without pragma).
- `test_fk_enforcement_cascade_deletes_items_on_raw_delete` — direct DELETE on
  a list must cascade to its items via `ON DELETE CASCADE`.

## Phase 2: Fix offline reliability

### ~~2.1 Persist list mutations to IndexedDB individually~~ ✓ done

Added `AddList(List)`, `UpdateList(List)`, `DeleteList(Uuid)` variants to `DbRequest` with
corresponding handlers in the background task (using `put` for upsert semantics) and
`add_list()`, `update_list()`, `delete_list()` public methods on `DbService`.

Both persistence sites updated: `apply_unified_mutation()` and the WebSocket handler's match block
now route list mutations to the new methods instead of logging "not persisting to IndexedDB yet".

1 test added: `test_db_request_has_list_crud_variants` — would fail to compile on pre-fix code
(variants didn't exist) and verifies all three variants can be constructed and matched correctly.

### ~~2.2 Route create_list and delete_list through apply_unified_mutation~~ ✓ done

`create_list`: removed the manual `lists.update` + `db.save_lists` + direct `pending.push` block;
now calls `apply_unified_mutation(Mutation::ListAdd(list))` instead. Bootstrap token creation runs
after, unchanged.

`delete_list`: removed the manual `lists.update(retain)` + `db.save_lists` + direct `pending.push`
block. The cascade cleanup (orphaned pending mutations) and current-list switch still run first (they
need to execute before the list disappears from state). The in-memory items cascade (`items.retain`)
runs just before `apply_unified_mutation(Mutation::ListDelete(list_id))`.

1 test added: `test_offline_create_then_delete_leaves_only_list_delete` — documents that the
cascade cleanup correctly removes a prior `ListAdd` from pending before `ListDelete` is enqueued,
and shows that `apply_unified_mutation`'s dedup (via `equals_for_dedup`) prevents duplicate
`ListAdd` mutations that the old direct-push path allowed.

### ~~2.3 Pass device_id through to HTTP sync~~ ✓ done

Added `device_id: String` to `SyncRequest::Sync` variant and `SyncService::sync()` signature.
`sync_mutations()` now accepts `device_id: String` and sets `device_id: Some(device_id)` in
`SyncRequestPayload` instead of the previous hardcoded `None`.

In `store.rs::sync_with_token`, `device_id` is extracted via
`self.device_id.with_value(|id| id.clone())` before entering closures and forwarded to both
`sync.sync()` call sites.

2 tests added to `sync_service::tests`:
- `test_sync_request_payload_includes_device_id` — verifies `Some(device_id)` serializes
  correctly into the JSON payload sent to the server.
- `test_sync_request_payload_old_behavior_had_null_device_id` — documents the pre-fix state
  (`device_id: None` → `"device_id":null`) so the regression is explicit.

## Phase 3: Fix conflict resolution

### ~~3.1 Carry mutation timestamps through apply methods~~ ✓ done

Added `updated_at: i64` to all five update mutation variants:
`ListUpdateName`, `ListUpdatePosition`, `ItemUpdateTitle`, `ItemSetComplete`,
`ItemUpdatePosition`. The `apply_to_lists` and `apply_to_items` methods now copy
`*updated_at` from the mutation onto the target instead of calling
`current_timestamp_ms()`. The backend `apply_mutation()` SQL also uses the
mutation's timestamp rather than the external `timestamp` parameter.

Construction sites updated: frontend `update_title()`, `toggle_complete()`,
`apply_position_update()` pass `current_timestamp_ms()`; the backend
`update_item` handler passes the already-captured `now`.

5 tests added to the shared crate (one per variant), each asserting that after
`apply_to_items` / `apply_to_lists`, the item/list's `updated_at` equals the
mutation's sentinel value — a value that `current_timestamp_ms()` would never
return. Tests fail to compile before the field exists, and at runtime before the
apply methods use it.

### ~~3.2 Implement LWW comparison in initial sync merge~~ ✓ done

Added `merge_items_lww(local, server) -> Vec<Item>` and
`merge_lists_lww(local, server) -> Vec<List>` to `shared/src/lib.rs`.
Both walk the server slice: if an ID exists on both sides, the version with
the strictly later `updated_at` wins; ties keep local. Items/lists present
only on the server are added; those only in local (offline-created) survive.
Result is sorted by `position`.

Two call sites in `store.rs` updated:
- **Items** (`fetch_all` callback): replaced the old unconditional
  "keep local" loop with `merge_items_lww(std::mem::take(local_items), server_items)`.
- **Lists** (startup `fetch_lists` callback): replaced the old
  "start from backend, append local-only" block with
  `merge_lists_lww(loaded_lists.clone(), backend_lists)`.
  The `local_only_lists` computation is kept separately for the existing
  "sync local-only lists to backend" step.

10 tests added to the shared crate covering both functions:
server-newer-wins, local-newer-wins, equal-timestamp-keeps-local,
server-only-added, local-only-kept (×2 for items and lists), plus
result-sorted-by-position. The two canonical regression cases
(`test_merge_items_server_newer_wins`, `test_merge_lists_local_newer_wins`)
document the exact bugs: the old items merge always kept local (server edit
lost), and the old lists merge always kept server (local offline rename lost).

### ~~3.3 Implement LWW comparison in apply_server_mutations~~ ✓ done

Added `item_mutation_wins_lww(mutation, local_updated_at: Option<i64>) -> bool`
and `list_mutation_wins_lww(mutation, local_updated_at: Option<i64>) -> bool` to
`shared/src/lib.rs`. Both return `false` (skip) for update-type mutations when
`mutation.updated_at <= local_updated_at`. Add/delete mutations always return
`true`. `None` (item/list not found locally) also returns `true`.

`apply_server_mutations` in `store.rs` updated in both its loops:
- List loop: look up `list.updated_at` by ID before calling `apply_to_lists`;
  skip with debug log if `list_mutation_wins_lww` returns false.
- Item loop (after dedup): look up `item.updated_at` by ID before calling
  `apply_to_items`; skip if `item_mutation_wins_lww` returns false.

11 tests added to the shared crate — server-older-skipped,
server-newer-applied, equal-timestamp-skipped, no-local-item-applies,
add-always-applies, delete-always-applies (×items and ×lists). The two
canonical regression cases (`test_item_mutation_wins_server_older_skipped`,
`test_list_mutation_wins_server_older_skipped`) document the bug: stale server
mutations must be dropped, not applied.

## Phase 4: Remove dead code

### ~~4.1 Clean up backend dead code~~ ✓ done

Removed six dead items and two stale `#[allow(dead_code)]` attributes:
- `MutationWithMetadata` struct in `backend/src/state.rs` — defined but never used
- `update_list()`, `delete_list()` in `backend/src/db.rs` — superseded by `apply_mutation()`
- `DbList::new()` in `backend/src/models.rs` — never called after unified mutation adoption
- `DbItem::new()` in `backend/src/models.rs` — last call site in `handlers.rs::create_item`
  updated to inline struct construction
- `WsMessage::Sync` variant in `backend/src/models.rs` — never constructed or matched
- `RequireCapability` struct in `backend/src/capability.rs` — unused extractor wrapper
- `AuthError::MissingToken` variant in `backend/src/capability.rs` — never constructed;
  removed variant and its `IntoResponse` match arm

`apply_mutation()` and `get_mutations_since_unified()` confirmed live (called from
`handlers.rs`); their `#[allow(dead_code)]` attributes and stale doc-comments removed.

No new tests needed — existing 86 tests continue to pass.

### ~~4.2 Move WsMessage to shared crate~~ ✓ done

`WsMessage` was defined independently in `backend/src/models.rs` and
`frontend/src/ws_service.rs`. The two copies had diverged: the frontend
still carried the long-removed `Sync { timestamp }` variant.

Added `WsMessage` to `shared/src/lib.rs` (the canonical, single definition).
Removed the local copies from both `models.rs` and `ws_service.rs`.
Updated imports: `handlers.rs` now takes `WsMessage` from `shared`;
`ws_service.rs` drops the now-redundant `serde::{Serialize, Deserialize}` import.
`MutationWithMetadata` in `ws_service.rs` is internal-only (not wire-format,
not `Serialize`), so it stays in the frontend crate.

Added `serde_json` as a dev-dependency to `shared/Cargo.toml` to support
wire-format tests.

2 tests added to the shared crate:
- `test_ws_message_unified_mutation_serialises_with_type_tag` — verifies the
  `serde(tag = "type")` envelope and full round-trip for `UnifiedMutation`
- `test_ws_message_ping_pong_round_trip` — verifies `Ping`/`Pong` round-trip

### ~~4.3 Remove duplicate DbItem in sync_service~~ ✓ done

`sync_service.rs` defined a local `DbItem` struct solely to deserialise
`GET /api/items` responses, then immediately converted every element to
`shared::Item` via a `From` impl.  The two types had identical fields;
the only difference was that the backend JSON also includes `created_at`,
which serde drops silently when the target type has no such field.

Removed `DbItem` and the `From<DbItem> for Item` impl.  `fetch_all_items()`
now deserialises the response directly into `Vec<Item>`, collapsing two
steps into one.

1 test added: `test_shared_item_deserialises_from_backend_json` — constructs
the exact JSON shape the backend sends (including the extra `created_at` key)
and asserts that `shared::Item` deserialises it correctly, documenting the
serde contract that makes the direct deserialization safe.

## Phase 5: Harden sync

### 5.1 Fix CORS configuration

**Problem**: `main.rs:63-67` — CORS config is parsed and logged but always overridden with `allow_origin(Any)`.

**Fix**: Actually use the parsed origins. When `CORS_ORIGINS=*`, use `Any`. Otherwise, parse the comma-separated list and use `AllowOrigin::list()`.

**File**: `crates/backend/src/main.rs`

### 5.2 Add exponential backoff to WebSocket reconnection

**Problem**: `ws_service.rs` — Hardcoded 2-second reconnect delay. Rapid reconnection wastes bandwidth and battery on mobile.

**Fix**: Start at 1s, double on each failure, cap at 30s, reset on successful connection.

**File**: `crates/frontend/src/ws_service.rs`

### 5.3 Trigger HTTP sync on WebSocket reconnect

**Problem**: When WebSocket reconnects, the client just starts receiving new broadcasts. Mutations that occurred during disconnection are only recovered via the 5-second periodic HTTP sync.

**Fix**: On WebSocket reconnect, immediately trigger an HTTP sync with `last_sync_timestamp` to catch up on missed mutations.

**Files**: `crates/frontend/src/ws_service.rs`, `crates/frontend/src/store.rs`

### 5.4 Increase broadcast channel buffer or handle overflow

**Problem**: `state.rs:28` — `broadcast::channel(100)`. If a slow client falls behind by 100+ mutations, they silently lose data.

**Fix**: Either increase to 1000 (simple) or handle `RecvError::Lagged` in the WebSocket handler by triggering a full resync for that client.

**File**: `crates/backend/src/state.rs`, `crates/backend/src/handlers.rs`

## Phase 6: Decide on capability auth

The token system is built across 4 files but enforces nothing. Pick one:

### Option A: Enforce it

- Add Axum middleware that extracts token from query param or header
- Apply to all data endpoints (items, lists, sync, WebSocket)
- Write integration tests for auth enforcement
- Update openapi.yaml with security schemes

### Option B: Remove it (recommended if single-user)

- Delete `capability.rs`
- Remove token endpoints from `handlers.rs` and `main.rs`
- Remove `share_tokens` table from migrations
- Remove `Permission` from shared crate
- Remove token storage from `db_service.rs` and `store.rs`
- Remove token logic from `sync_service.rs`

Either option is better than the current state of "built but not enforced."

## Phase 7: Testing and observability

### 7.1 Add frontend unit tests

Currently zero. Priority areas:
- `Mutation::apply_to_items` / `apply_to_lists` (shared crate, testable natively)
- Position calculation in reorder operations
- Deduplication logic
- Merge logic for initial sync

### 7.2 Fix deployment path mismatches

- `deployment/grab-anything.service` ExecStart path doesn't match what `deploy.sh` installs
- Caddyfile `root` directive doesn't match deploy.sh's `REMOTE_PATH`
- Reconcile and test a full deployment cycle

### 7.3 Add structured logging

- Replace `debug_log!` macros with structured tracing spans
- Add request ID propagation
- Add a `/metrics` endpoint or structured JSON log output for sync health

---

## Quick reference: what NOT to change

These are the strongest parts of the architecture. Protect them:

1. **Unified `Mutation` enum** in shared crate
2. **`Mutation::sort_by_dependency()`** — correct, well-tested
3. **Dual-channel sync** (WS primary, HTTP fallback)
4. **Integration tests** in `sync_integration_test.rs`
5. **Actor pattern** in `db_service.rs` and `sync_service.rs`
