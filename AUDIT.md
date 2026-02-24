# Technical Audit — February 2026

Performed after ~2 months of inactivity. Based on full git history (57 commits, Dec 2–19 2025) and complete codebase read.

## Architectural Evolution

### Timeline

| Date | Phase | Key Event |
|------|-------|-----------|
| Dec 2 | Bootstrap | Custom `grocery_list.rs` + hand-rolled IndexedDB. PWA shell. No backend. |
| Dec 7 | **Rewrite #1** | "Throw away everything and use Leptos example code." Original frontend deleted. |
| Dec 8 | Store + Sync | `ItemStore` pattern. `db_service.rs`. Backend (SQLite + REST). HTTP sync. |
| Dec 10 | WebSocket | Dual-channel sync (WS primary, HTTP fallback). UUID v7. |
| Dec 11–12 | Hardening | Timestamps. WS/HTTP race condition fix. SortableJS replaces HTML5 DnD. |
| Dec 17–18 | Multi-list | Schema expanded. Dual mutation enums. Largest commit: "pretty buggy" (+1,950 lines). |
| Dec 19 | **Unification** | Single `Mutation` enum (-752 lines). Shared crate extraction. Integration tests. |
| Dec 19+ | **WIP** | Capability-based auth (`capability.rs`), deployment scripts. Never committed. |

### Recurring Patterns

1. **Rewrite-then-stabilize**: Features land acknowledged-buggy, followed by rapid fixes.
2. **Reordering rewritten 3 times**: Manual positions → HTML5 DnD → SortableJS.
3. **Complexity arc**: store.rs grew to peak during multi-list, then pruned by unification. Net trend: improving.
4. **Planning doc accumulation**: 9+ markdown files reflecting point-in-time intent, most now stale.

### Abandoned Approaches

| Component | Created | Deleted | Replacement |
|-----------|---------|---------|-------------|
| `grocery_list.rs` | Dec 2 | Dec 7 | Leptos TodoMVC-derived components |
| `storage.rs` | Dec 2 | Dec 7 | `db_service.rs` |
| `mutation.rs` | Dec 8 | Dec 8 | Absorbed into `store.rs` |
| `drop_zone.rs` | Dec 10 | Dec 12 | SortableJS |
| Dual mutation enums | Dec 17 | Dec 19 | Unified `Mutation` enum |

## Current Architecture

```
crates/shared/src/lib.rs     — Mutation enum (9 variants), Item, List, Permission, helpers
crates/frontend/              — Leptos 0.8 CSR WASM app
  src/store.rs                — Central state: signals + IndexedDB + WS + HTTP sync
  src/db_service.rs           — IndexedDB actor (items, lists, pending_mutations, tokens)
  src/sync_service.rs         — HTTP sync actor
  src/ws_service.rs           — WebSocket client with auto-reconnect
  src/components/             — app.rs, dashboard.rs, item_list_view.rs, item_view.rs
  public/service-worker.js    — Cache-first for static assets, network-only for API
crates/backend/               — Axum 0.8 server
  src/db.rs                   — SQLite (sqlx), migrations, unified mutation application
  src/handlers.rs             — REST + WebSocket handlers
  src/capability.rs           — Token auth (built, not enforced on data endpoints)
  src/state.rs                — AppState with broadcast channel
```

## Risk Assessment

### Critical

| # | Risk | Location | Detail |
|---|------|----------|--------|
| 1 | LWW not implemented | `shared/src/lib.rs`, `store.rs` | `apply_to_items`/`apply_to_lists` regenerate `updated_at` to local `current_timestamp_ms()`, destroying original mutation timestamp. Initial fetch merge keeps local version and ignores server. Multi-device edits silently lost. |
| 2 | List offline persistence gap | `store.rs:364-369` | List mutations NOT individually persisted to IndexedDB. Offline list creation survives as pending mutation, but list state lost on browser close before sync. |

### High

| # | Risk | Location | Detail |
|---|------|----------|--------|
| 3 | SortableJS position bug | `item_list_view.rs:140-164` | Drag handler indexes into all-items array using DOM indices from current-list-only view. Wrong positions in multi-list. |
| ~~4~~ | ~~Server mutation dedup bug~~ | ~~`store.rs:498`~~ | **Fixed**: extracted to `shared::dedup_item_mutations()` with `(mutation_type, target_id)` key. 7 tests in shared crate. |
| ~~5~~ | ~~SQLite FK not enabled~~ | ~~`db.rs`~~ | **Fixed**: `Database::new()` now uses `SqliteConnectOptions::foreign_keys(true)` explicitly. SQLx 0.8 already set this by default; the fix documents the intent and guards against future library changes. 2 raw-SQL FK tests added. |
| 6 | CORS always allows Any | `main.rs:63-67` | Config parsed and logged but ignored. `CorsLayer::new().allow_origin(Any)` always applied. |

### Medium

| # | Risk | Location | Detail |
|---|------|----------|--------|
| ~~7~~ | ~~Memory leak in ApiError~~ | ~~`handlers.rs:50`~~ | **Fixed**: each match arm calls `.into_response()` directly; `BadRequest` uses owned `String`. 4 handler unit tests added. |
| 8 | Auth not enforced | `main.rs:69-81` | Capability tokens exist but no middleware guards data endpoints or WebSocket. |
| 9 | Broadcast channel overflow | `state.rs:28` | Buffer=100. Slow clients silently lose mutations. |
| 10 | No WS reconnect sync | `ws_service.rs` | After reconnect, missed mutations only recovered via HTTP periodic sync (up to 5s). |

### Low

| # | Risk | Location | Detail |
|---|------|----------|--------|
| 11 | `device_id: None` in HTTP sync | `sync_service.rs:361` | All HTTP-synced mutations unattributed server-side. |
| 12 | `sequence_number` not persisted | `store.rs` | Resets to 0 on reload. No server dependency today. |
| 13 | SortableJS `.forget()` leak | `item_list_view.rs` | One closure leaked per mount. Negligible. |
| ~~14~~ | ~~`add_item` position across all lists~~ | ~~`store.rs:838`~~ | **Fixed**: `shared::next_item_position()` filters by `list_id` before folding. 4 tests in shared crate. |

## Dead Code

| Location | Item | Detail |
|----------|------|--------|
| `backend/src/state.rs` | `MutationWithMetadata` | Defined, never used. |
| `backend/src/db.rs` | `update_list()`, `delete_list()` | Superseded by `apply_mutation()`. |
| `backend/src/models.rs` | `DbList::new()`, `DbItem::new()`, `WsMessage::Sync` | Never called/constructed. |
| `backend/src/capability.rs` | `RequireCapability`, `AuthError::MissingToken` | No extractor impl, never constructed. |
| `frontend/src/ws_service.rs` | `WsMessage` enum | Duplicated from backend; should be in shared crate. |
| `frontend/src/sync_service.rs` | `DbItem` struct | Local duplicate for deserialization. |

## Offline-First Assessment

| Capability | Status | Gap |
|-----------|--------|-----|
| App loads offline | Works | Service worker caches shell |
| Item CRUD offline | Works | Mutations → signals + IndexedDB |
| List creation offline | **Partial** | Pending mutation persisted, but list state not individually saved to IndexedDB |
| Pending mutations survive reload | Works | IndexedDB `pending_mutations` store |
| Sync on reconnect | Works | Network listener + 5s periodic fallback |

## Conflict Resolution Assessment

**Stated strategy**: Last-Write-Wins using `updated_at` timestamps.

**Actual behavior**: "Last mutation processed by backend wins." No timestamp comparison occurs anywhere. The `apply_to_*` methods regenerate timestamps on every application. The initial fetch merge silently keeps local versions. This is deterministic in the single-server case but is NOT timestamp-based LWW.

**What works well**:
- Add operations: idempotent via existence check (`INSERT OR IGNORE` backend, `vec.any()` frontend)
- Delete operations: tombstones in `deleted_lists` table prevent resurrection
- Dependency ordering: `Mutation::sort_by_dependency()` ensures lists sync before items

## Unfinished Evolution

1. **Capability auth**: Complete backend, partial frontend, zero enforcement. Either ship or remove.
2. **`create_list()` / `delete_list()` bypass `apply_unified_mutation()`**: The unification refactor didn't fully reach these paths.
3. **Initial sync merge**: "Keep local version" is a placeholder, not a strategy.

## Maturity Assessment

| Dimension | Rating |
|-----------|--------|
| Architectural maturity | Late prototype / early beta |
| Single-device reliability | Reliable |
| Multi-device reliability | Unreliable (no real conflict resolution) |
| Sync robustness | 4/10 |
| Code quality | Good for velocity. Clean module boundaries. Shared crate was the right call. |
| Stability trend | Improving (Dec 19 refactors reduced complexity significantly) |

## Recommended Priorities

### 30 Days — Hardening

- Implement actual LWW (carry mutation timestamps, compare in apply methods)
- Fix list persistence to IndexedDB
- Fix SortableJS position calculation (filter by current list)
- Fix server mutation dedup HashMap bug
- Enable SQLite `PRAGMA foreign_keys = ON`
- Route `create_list()`/`delete_list()` through `apply_unified_mutation()`
- Delete dead code and stale planning documents

### 60 Days — Completion

- Decide on capability auth: enforce or revert
- Implement CORS configuration properly
- Move `WsMessage` to shared crate
- Add exponential backoff to WebSocket reconnection
- Add frontend tests (currently zero)
- Fix deployment path mismatches

### 90 Days — Production Readiness

- Structured logging and metrics endpoint
- WS reconnect triggers immediate HTTP sync
- Position rebalancing for fractional precision
- Load test broadcast channel
- Implement proper CI/CD pipeline
- Security audit of capability token system

## What to Protect

1. **Unified `Mutation` enum** in shared crate — best architectural decision in the repo
2. **Dependency sorting** (`sort_by_dependency`) — correct, well-tested
3. **Dual-channel sync** (WS + HTTP fallback) — good design, needs edge case work
4. **Integration tests** in `sync_integration_test.rs` — caught real bugs
