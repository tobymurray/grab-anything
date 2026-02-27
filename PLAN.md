# Implementation Plan

Ordered work items for grab-anything. Phases 1–4 are complete. Phases 5+ are the active roadmap.

---

## Completed Work

<details>
<summary>Phase 1: Fix correctness bugs (all done)</summary>

- [x] **1.1** Fix SortableJS position calculation for multi-list — `calculate_reorder_position()` in shared crate, filters by list_id + mode, 8 tests
- [x] **1.2** Fix server mutation dedup bug — `shared::dedup_item_mutations()` with `(mutation_type, target_id)` key, 7 tests
- [x] **1.3** Fix add_item position scoping — `shared::next_item_position()` filters by list_id, 4 tests
- [x] **1.4** Fix memory leak in ApiError::BadRequest — removed `msg.leak()`, 4 handler tests
- [x] **1.5** Enable SQLite foreign key enforcement — explicit `.foreign_keys(true)`, 2 raw-SQL FK tests

</details>

<details>
<summary>Phase 2: Fix offline reliability (all done)</summary>

- [x] **2.1** Persist list mutations to IndexedDB individually — `AddList`/`UpdateList`/`DeleteList` in `DbRequest`, 1 test
- [x] **2.2** Route `create_list`/`delete_list` through `apply_unified_mutation` — removed manual signal+DB+pending blocks, 1 test
- [x] **2.3** Pass `device_id` through to HTTP sync — threaded through `SyncRequest::Sync` → `SyncRequestPayload`, 2 tests

</details>

<details>
<summary>Phase 3: Fix conflict resolution (all done)</summary>

- [x] **3.1** Carry mutation timestamps through apply methods — `updated_at` on all 5 update variants, 5 tests
- [x] **3.2** Implement LWW merge in initial sync — `merge_items_lww`/`merge_lists_lww` in shared, 10 tests
- [x] **3.3** Implement LWW guard in `apply_server_mutations` — `item_mutation_wins_lww`/`list_mutation_wins_lww`, 11 tests

</details>

<details>
<summary>Phase 4: Remove dead code (all done)</summary>

- [x] **4.1** Clean up backend dead code — 6 dead items + 2 stale `#[allow(dead_code)]` removed
- [x] **4.2** Move `WsMessage` to shared crate — single definition, removed duplicates, 2 wire-format tests
- [x] **4.3** Remove duplicate `DbItem` in sync_service — direct `Vec<Item>` deserialization, 1 serde contract test

</details>

<details>
<summary>Phase 5: Harden sync (partially done)</summary>

- [x] **5.2** Add exponential backoff to WebSocket reconnection — starts at 1s, doubles on failure, caps at 30s, resets on success; `connect_impl` now returns `Ok(())` for normal disconnect vs `Err` for failed-to-open
- [x] **5.3** Trigger HTTP sync on WebSocket reconnect — `connected_signal()` on `WebSocketService` + `Effect::new` in `setup_ws_reconnect_sync` detects false→true transitions; `trigger_reconnect_sync` always fires (even with empty pending queue) to fetch missed server mutations via `last_sync_timestamp`
- [x] **5.4** Handle broadcast channel overflow — buffer raised 100→1000; backend catches `RecvError::Lagged(n)` and sends `WsMessage::ResyncRequired { missed: n }` instead of silently dropping; frontend `resync_trigger: RwSignal<u64>` increments on receipt; `setup_ws_resync_handler` Effect watches it and calls `trigger_reconnect_sync`; 1 wire-format test

</details>

---

## Phase 5: Harden sync

### 5.1 Fix CORS configuration

- [ ] When `CORS_ORIGINS=*`, use `AllowOrigin::any()`
- [ ] Otherwise, parse comma-separated list into `HeaderValue`s and use `AllowOrigin::list()`
- [ ] Remove the hardcoded `allow_origin(Any)` override
- [ ] Add integration test: non-whitelisted origin gets rejected

**File**: `crates/backend/src/main.rs`

---

## Phase 6: Decide on capability auth

The token system is built across 4 files but enforces nothing. Pick one:

### Option A: Enforce it

- [ ] Add Axum middleware that extracts token from query param or `Authorization` header
- [ ] Apply to all data endpoints (items, lists, sync, WebSocket)
- [ ] Write integration tests for auth enforcement
- [ ] Update `openapi.yaml` with security schemes

### Option B: Remove it (recommended if single-user)

- [ ] Delete `capability.rs`
- [ ] Remove token endpoints from `handlers.rs` and `main.rs`
- [ ] Remove `share_tokens` table from migrations
- [ ] Remove `Permission` from shared crate
- [ ] Remove token storage from `db_service.rs` and `store.rs`
- [ ] Remove token logic from `sync_service.rs`

Either option is better than the current state of "built but not enforced."

---

## Phase 7: Testing and observability

### 7.1 Expand test coverage

Current: 58 tests (shared: LWW/dedup/reorder/merge, backend: FK/idempotency/cascade/sync, frontend: sync errors/serialization/offline pipeline).

Priority gaps:
- [ ] Backend handler integration tests (actual HTTP requests via `axum::test`)
- [ ] WebSocket message round-trip tests (connect, send mutation, verify broadcast)
- [ ] Frontend: WASM integration tests for `DbService` (requires `wasm-bindgen-test` + browser)
- [ ] Stress test: apply 1000 mutations and verify final state

### 7.2 Fix deployment path mismatches

- [ ] `deploy.sh` generates systemd service inline — remove or sync `deployment/grab-anything.service`
- [ ] Add `STATIC_FILES_PATH` to the generated `.env` (currently relies on Caddy, backend fallback points wrong)
- [ ] Test a full deploy cycle end-to-end

### 7.3 Add structured logging

- [x] Replace `debug_log!` macros in frontend with `log_debug!` abstraction — `#[macro_export]` in `lib.rs`, expands to `leptos::logging::debug_log!` in debug builds and is a no-op in release (`#[cfg(not(debug_assertions))]`); 174 call sites updated across 5 files
- [x] Add request ID propagation in backend — tower-http `SetRequestIdLayer` + `PropagateRequestIdLayer` + `TraceLayer::make_span_with` that reads `X-Request-Id`; applied via `ServiceBuilder` so the ID is set before the span is created
- [x] Add sync health metrics — `ws_client_count: Arc<AtomicUsize>` and `mutation_count: Arc<AtomicU64>` in `AppState`; logged on WS connect/disconnect and as `queue_depth` when a client lags; `broadcast_mutation` warns when channel pressure exceeds 500

### 7.4 Fix OpenAPI drift

- [x] `WsSync` was already absent — nothing to remove
- [x] `updated_at` was already present on all 5 update mutation schemas — nothing to add
- [x] Validated spec against actual handlers:
  - Fixed `DELETE /api/items/{id}` response: `200 + body` → `204 No Content` (matches `StatusCode::NO_CONTENT`)
  - Added 4 missing token endpoints: `POST /api/lists/{id}/tokens`, `POST /api/lists/{id}/tokens/authorized`, `DELETE /api/tokens/revoke`, `GET /api/tokens/info`
  - Added `WsResyncRequired` schema and discriminator entry (added in 5.4)
  - Added `CreateTokenRequest`, `CreateTokenResponse`, `TokenInfoResponse` schemas
  - Updated `/api/ws` description to document `ResyncRequired` and overflow handling
  - Added `tokens` tag

---

## Phase 8: Microsoft To-Do parity

Features needed to match core Microsoft To-Do functionality:

### 8.1 Item features

- [ ] Due dates (date picker, overdue highlighting)
- [ ] Reminders / notifications (requires Notification API)
- [ ] Notes/description field (multi-line body text per item)
- [ ] Steps/subtasks (nested items within an item)
- [ ] Importance/star flag
- [ ] Recurring tasks

### 8.2 List features

- [ ] List renaming (inline edit on dashboard)
- [ ] List sharing (requires enforcing capability auth first — Phase 6)
- [ ] Smart lists ("My Day", "Important", "Planned", "Assigned to me")
- [ ] List grouping / folders
- [ ] List themes / colors

### 8.3 UX improvements

- [ ] Swipe-to-complete on mobile
- [ ] Keyboard shortcuts (j/k navigation, x to complete, d to delete)
- [ ] Undo for destructive actions (delete item/list) with toast notification
- [ ] Search across all lists
- [ ] Item count badges on dashboard cards (active vs total)
- [ ] Empty state illustrations

### 8.4 Infrastructure for parity

- [ ] Per-field conflict resolution (currently whole-item LWW — concurrent title + complete edits lose one)
- [ ] Position rebalancing when fractional positions lose precision (after many reorders)
- [ ] Push notifications via web push API
- [ ] Multi-user support (requires auth enforcement)

---

## Quick reference: what NOT to change

These are the strongest parts of the architecture. Protect them:

1. **Unified `Mutation` enum** in shared crate
2. **`Mutation::sort_by_dependency()`** — correct, well-tested
3. **Dual-channel sync** (WS primary, HTTP fallback)
4. **LWW helpers** — `merge_*_lww`, `*_mutation_wins_lww`
5. **Integration tests** in `sync_integration_test.rs`
6. **Actor pattern** in `db_service.rs` and `sync_service.rs`
