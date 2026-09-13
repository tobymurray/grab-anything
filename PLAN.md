# Implementation Plan

Ordered work items for grab-anything. Phases 1–4 and most of Phase 5/7 are complete. Phases 5.1, 6, and 7.1–7.2 remain, followed by the To-Do parity roadmap.

---

## Completed Work

<details>
<summary>Phase 1: Fix correctness bugs (all done)</summary>

- [x] **1.1** Fix SortableJS position calculation for multi-list
- [x] **1.2** Fix server mutation dedup bug
- [x] **1.3** Fix add_item position scoping
- [x] **1.4** Fix memory leak in ApiError::BadRequest
- [x] **1.5** Enable SQLite foreign key enforcement

</details>

<details>
<summary>Phase 2: Fix offline reliability (all done)</summary>

- [x] **2.1** Persist list mutations to IndexedDB individually
- [x] **2.2** Route create_list/delete_list through apply_unified_mutation
- [x] **2.3** Pass device_id through to HTTP sync

</details>

<details>
<summary>Phase 3: Fix conflict resolution (all done)</summary>

- [x] **3.1** Carry mutation timestamps through apply methods
- [x] **3.2** Implement LWW merge in initial sync
- [x] **3.3** Implement LWW guard in apply_server_mutations

</details>

<details>
<summary>Phase 4: Remove dead code (all done)</summary>

- [x] **4.1** Clean up backend dead code
- [x] **4.2** Move WsMessage to shared crate
- [x] **4.3** Remove duplicate DbItem in sync_service

</details>

<details>
<summary>Phase 5: Harden sync (5.2–5.4 done)</summary>

- [x] **5.2** Add exponential backoff to WebSocket reconnection (1s→30s cap)
- [x] **5.3** Trigger HTTP sync on WebSocket reconnect
- [x] **5.4** Handle broadcast channel overflow (ResyncRequired)

</details>

<details>
<summary>Phase 7: Testing and observability (7.3–7.4 done)</summary>

- [x] **7.3** Structured logging, request ID propagation, sync health metrics
- [x] **7.4** Fix OpenAPI drift

</details>

---

## Phase 5: Harden sync (remaining)

### 5.1 Fix CORS configuration

- [ ] When `CORS_ORIGINS=*`, use `AllowOrigin::any()`
- [ ] Otherwise, parse comma-separated list into `HeaderValue`s and use `AllowOrigin::list()`
- [ ] Remove the hardcoded `allow_origin(Any)` override
- [ ] Add integration test: non-whitelisted origin gets rejected

**File**: `crates/backend/src/main.rs`

---

## Phase 6: Multi-user auth via capability tokens

**Decision**: Enforce the existing capability token system. No user accounts. Possession of a token grants access to exactly one list. Sharing = sharing a write-token URL. Multi-device = share your write token with yourself.

**Auth transport**: `Authorization: Bearer TOKEN` header for HTTP; `?token=TOKEN` query param for WebSocket handshake (browsers don't support custom WS headers). Each sync request is scoped to one list; the list_id is inferred from the verified token.

**Broadcast isolation**: Replace the global `broadcast::Sender<Mutation>` with a tagged channel `broadcast::Sender<(Uuid, Mutation)>` where the `Uuid` is the `list_id`. WebSocket clients filter by their authorized list_ids (6.3). This prevents mutations leaking across lists.

### 6.1 — Per-list broadcast channel (backend infrastructure)

- [x] Change `AppState.mutation_tx` type from `broadcast::Sender<Mutation>` to `broadcast::Sender<(Uuid, Mutation)>`
- [x] Rename `broadcast_mutation()` → `broadcast_to_list(list_id, mutation)`
- [x] Add `get_item_list_id(item_id)` DB helper (for pre-delete list_id lookup)
- [x] Add `resolve_list_id(state, mutation)` handler helper (DB lookup for item mutations)
- [x] Update all broadcast call sites in `handlers.rs` to supply `list_id`
- [x] Update WS send task to destructure `(list_id, mutation)` from broadcast

### 6.2 — Token enforcement on HTTP endpoints

- [x] Add `ExtractToken` extractor: reads `Authorization: Bearer TOKEN` or `?token=TOKEN`, calls `verify_token()`, yields `TokenInfo { list_id, permission }`
- [x] Apply to all data routes: `GET /api/lists`, `POST /api/sync`, `GET/POST/DELETE /api/items`
- [x] `POST /api/sync`: filter returned mutations to `token.list_id`; reject incoming mutations that don't match `token.list_id`
- [x] `GET /api/lists`: return only the list identified by `token.list_id`
- [x] Write integration tests: 403 with no token, 403 with wrong list token, 200 with valid token

### 6.3 — WebSocket auth (single connection, multi-list)

- [x] Add `WsMessage::Auth { tokens: Vec<String> }` and `WsMessage::AuthAck { subscribed_lists: Vec<Uuid> }` variants to shared crate
- [x] WS handler: on connect, wait up to 5 s for `Auth` message; verify all tokens; subscribe to each list's broadcast channel; send `AuthAck`
- [x] WS send task: filter `(list_id, mutation)` pairs — only forward if `list_id` is in the client's authorized set
- [x] WS recv task: verify incoming mutation's `list_id` is in authorized set before applying
- [x] Write tests: unauthenticated WS closes after 5 s; authed client receives only its lists' mutations

### 6.4 — Frontend: send tokens

- [x] Load token from IndexedDB per list_id before all HTTP requests
- [~] Include `Authorization: Bearer {token}` header in all fetch calls (sync, REST) — shipped as `?token=` query parameter instead; see AUDIT R1e
- [x] ~~Include `?token={token}` in WebSocket URL~~ — superseded by the in-band `Auth` message
- [x] After WS connect, send `WsMessage::Auth { tokens: all_stored_tokens }`
- [~] Handle 403 responses: surfaced in the error banner as non-retriable; no token clearing/redirect

### 6.5 — Frontend: share flow

- [x] "Share" button on list: `POST /api/lists/{id}/tokens/authorized?token=MY_TOKEN` → get new write token
- [x] Show copyable URL: `https://app.example.com/join/{new_token}`
- [x] Add `/join/:token` Leptos route:
  - `GET /api/tokens/info?token=TOKEN` → list name + list_id
  - Show "Accept access to '{list name}'?" confirmation
  - On accept: save token to IndexedDB, sync list, redirect to `/list/{list_id}`

### 6.6 — Fix CORS

- [x] Move CORS fix here (was 5.1): parse `CORS_ORIGINS` into `Vec<HeaderValue>`, apply strict `CorsLayer`
- [ ] Write integration test: request from non-whitelisted origin is rejected

---

## Phase 7: Testing and deployment (remaining)

### 7.1 Expand test coverage

Current: 138 Rust tests (shared 59: LWW/dedup/reorder/merge/wire-format; backend 40: FK/idempotency/cascade/sync/HTTP auth/WS auth; frontend 39: sync errors/serialization/offline pipeline) plus 38 Playwright e2e tests (Firefox).

Priority gaps:
- [ ] Backend handler integration tests (actual HTTP requests via `axum::test`)
- [ ] WebSocket message round-trip tests (connect, send mutation, verify broadcast)
- [ ] Frontend: WASM integration tests for `DbService` (requires `wasm-bindgen-test` + browser)
- [ ] Stress test: apply 1,000 mutations and verify final state

### 7.2 Fix deployment path mismatches

- [ ] `deploy.sh` generates systemd service inline — remove or sync `deployment/grab-anything.service`
- [ ] Add `STATIC_FILES_PATH` to the generated `.env` (currently relies on Caddy, backend fallback points to wrong path)
- [ ] Test a full deploy cycle end-to-end

---

## Phase 8: Production hardening

### 8.1 Surface errors to users

- [ ] Add a toast/snackbar component for transient notifications
- [ ] Show failed mutation errors (read `failed_mutations` signal)
- [ ] Show offline banner (already exists in `item_list_view.rs` — extend to dashboard)
- [ ] Show sync status indicator (syncing / synced / offline)

### 8.2 Fix Closure leaks

- [ ] Replace `Closure::forget()` in SortableJS setup with `Closure` stored in component state
- [ ] Verify network listener closures are truly app-lifetime (acceptable leak)

### 8.3 Harden IndexedDB error handling

- [ ] Replace `unwrap()` calls in `db_service.rs` with `.expect("context")` or proper error propagation
- [ ] Surface critical DB failures (e.g., quota exceeded) to the user via toast
- [ ] Add IndexedDB health check on startup

### 8.4 Add SortableJS local fallback

- [ ] Bundle `Sortable.min.js` locally instead of loading from CDN
- [ ] Or add SRI hash to the CDN `<script>` tag

### 8.5 Improve WASM binary size

- [ ] Run `twiggy top` to identify largest contributors
- [ ] Evaluate whether `indexed-db` or `gloo-net` can be replaced with lighter alternatives
- [ ] Consider `wasm-split` for lazy-loading rarely-used code paths

---

## Phase 9: Microsoft To-Do parity

Features needed to match core Microsoft To-Do functionality.

### 9.1 Item features

- [ ] Due dates (date picker, overdue highlighting)
- [ ] Notes/description field (multi-line body text per item)
- [ ] Steps/subtasks (nested checklist within an item)
- [ ] Importance/star flag
- [ ] Recurring tasks
- [ ] Reminders / notifications (requires Notification API + push subscription)

### 9.2 List features

- [ ] List renaming (inline edit on dashboard)
- [x] List sharing (share links, Phase 6.5)
- [ ] Smart lists ("My Day", "Important", "Planned")
- [ ] List grouping / folders
- [ ] List themes / colors

### 9.3 UX improvements

- [ ] Swipe-to-complete on mobile
- [ ] Keyboard shortcuts (j/k navigation, x to complete, d to delete)
- [ ] Undo for destructive actions (delete item/list) with toast notification
- [ ] Search across all lists
- [ ] Item count badges on dashboard cards (total / completed)
- [ ] Empty state illustrations
- [ ] Sorting options (alphabetical, date created, due date, importance)

### 9.4 Infrastructure for parity

- [ ] Per-field conflict resolution (current whole-item LWW loses concurrent edits to different fields)
- [ ] Position rebalancing when fractional positions lose precision (after many reorders)
- [ ] Push notifications via Web Push API
- [ ] Multi-user support (requires auth enforcement from Phase 6)
- [ ] Logical clocks (Lamport or hybrid) to replace wall-clock LWW

---

## Quick reference: what NOT to change

These are the strongest parts of the architecture. Protect them:

1. **Unified `Mutation` enum** in shared crate
2. **`Mutation::sort_by_dependency()`** — correct, well-tested
3. **Dual-channel sync** (WS primary, HTTP fallback)
4. **LWW helpers** — `merge_*_lww`, `*_mutation_wins_lww`
5. **Integration tests** in `sync_integration_test.rs`
6. **Actor pattern** in `db_service.rs` and `sync_service.rs`
7. **`log_debug!` macro** — zero-cost release logging
