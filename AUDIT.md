# Technical Audit — February 2026

Full codebase review after completion of Phases 1–4 (correctness, offline reliability, conflict resolution, dead code removal). Based on git history (67 commits), all source files, and test results.

## Executive Summary

The codebase has matured significantly since the initial audit (also February 2026). All critical and high-severity bugs have been fixed. LWW conflict resolution is implemented. Dead code has been removed. Test coverage has grown from near-zero to 58 tests across 3 crates. The remaining issues are operational (CORS, auth enforcement, reconnect behavior) rather than data-correctness.

## Current State

### What Works Well

| Area | Assessment |
|------|------------|
| Unified mutation system | 9 idempotent variants, dependency-sorted, shared across all layers. Best architectural decision in the codebase. |
| Offline item/list CRUD | Full IndexedDB persistence via individual `AddList`/`UpdateList`/`DeleteList` operations. Pending mutations survive browser close. |
| LWW conflict resolution | `merge_items_lww`/`merge_lists_lww` for initial sync. `item_mutation_wins_lww`/`list_mutation_wins_lww` guards in `apply_server_mutations`. Timestamps carried through mutation apply methods. |
| Dual-channel sync | WebSocket primary, HTTP fallback every 5s. Correct channel selection logic. |
| FK safety | SQLite FK enforcement explicit. Tombstones prevent list resurrection. Cascade deletes work. Integration tests verify both. |
| Test coverage | 58 tests: shared (helpers, LWW, reorder, dedup), backend (FK, idempotency, cascade, sync), frontend (sync errors, serialization, offline pipeline). |
| Actor pattern | `DbService` and `SyncService` use message-passing via `mpsc::unbounded_channel`. Clean separation of concerns. |

### Resolved Issues (Phases 1–4)

All of the following were critical/high in the prior audit and are now fixed with tests:

- SortableJS position calculation scoped to current list + display mode
- Server mutation dedup uses `(mutation_type, target_id)` composite key
- `add_item` position scoped to current list via `next_item_position()`
- Memory leak in `ApiError::BadRequest` eliminated (no more `msg.leak()`)
- SQLite FK enforcement made explicit
- List mutations individually persisted to IndexedDB
- `create_list`/`delete_list` routed through `apply_unified_mutation`
- `device_id` forwarded through HTTP sync
- LWW timestamps carried through apply methods
- LWW merge in initial sync and `apply_server_mutations`
- Dead code removed (6 backend items, `WsMessage` unified to shared crate, duplicate `DbItem` removed)

## Open Risks

### High

| # | Risk | Location | Detail |
|---|------|----------|--------|
| 1 | **CORS always allows Any** | `main.rs:60` | `CorsLayer::new().allow_origin(Any)` hardcoded. `Config.cors_origins` is parsed, logged, and ignored. Any origin can hit the API. |
| 2 | **Auth not enforced** | `main.rs:63–81` | Capability token CRUD endpoints exist and work, but no middleware guards data endpoints (items, lists, sync, WebSocket). Anyone with network access has full read/write. |
| 3 | **Broadcast channel overflow** | `state.rs:28` | `broadcast::channel(100)`. A client that falls 100+ messages behind silently loses mutations via `RecvError::Lagged`. No recovery mechanism. |

### Medium

| # | Risk | Location | Detail |
|---|------|----------|--------|
| 4 | **No WS reconnect catch-up** | `ws_service.rs:69–71` | After reconnect, missed mutations are only recovered via the 5s HTTP periodic sync. Could be up to 5 seconds of stale UI. |
| 5 | **Fixed 2s reconnect delay** | `ws_service.rs:71` | No exponential backoff. Under sustained outage, the client attempts reconnection every 2s indefinitely — wasteful on mobile/battery. |
| 6 | **`Closure::forget()` leak** | `item_list_view.rs:170` | SortableJS `onEnd` closure is `.forget()`-ed on every Effect re-run. One leaked closure per component mount. Negligible per-session but technically unbounded. |
| 7 | **`sequence_number` resets on reload** | `store.rs` | Starts at 0 each session. No server dependency today, but would break if used for causal ordering later. |

### Low

| # | Risk | Location | Detail |
|---|------|----------|--------|
| 8 | **Deployment file inconsistencies** | `deployment/` | Checked-in `grab-anything.service` and `Caddyfile` are reference copies; `deploy.sh` generates the real ones inline. The checked-in files may drift. |
| 9 | **`STATIC_FILES_PATH` mismatch** | `deploy.sh` | `.env` on server doesn't set `STATIC_FILES_PATH`. Backend defaults to `../frontend/dist`, but deploy puts frontend at `$REMOTE_PATH/frontend/`. Currently works because Caddy serves static files directly, but backend's fallback `ServeDir` points to a wrong path. |
| 10 | **OpenAPI drift** | `openapi.yaml` | Still references removed `WsSync` message variant. Update mutation schemas missing `updated_at` field added in Phase 3.1. |

## WASM Performance Assessment

### Binary Size

Release profile uses `opt-level = 'z'` + LTO + `codegen-units = 1` + `panic = 'abort'`. This is the correct configuration for WASM size optimization.

**Potential concern**: The `indexed-db` crate (0.4) and `gloo-net` add non-trivial WASM size. No tree-shaking audit has been done.

**Recommendation**: Run `twiggy top` on the release `.wasm` to identify the largest contributors. Consider `wasm-opt -Oz` in the build pipeline (the `compress-wasm.sh` script exists but its contents weren't audited).

### Runtime Performance

| Area | Assessment |
|------|------------|
| Reactive updates | Leptos signals are fine-grained. `items.get()` and `lists.get()` return full `Vec` clones on every access — this is O(n) per render cycle but acceptable for to-do list scale (< 1000 items). |
| IndexedDB I/O | Actor pattern serializes all DB operations through a single channel. No batching — each mutation triggers a separate IndexedDB transaction. Adequate for current scale. |
| SortableJS FFI | One `wasm_bindgen` FFI call per drag event. Clean boundary. No hot-path FFI. |
| WebSocket | Text-mode JSON over WebSocket. Binary (MessagePack/CBOR) would reduce bandwidth but adds complexity for marginal benefit at current scale. |

**Not a bottleneck today**. The architecture would need rethinking at ~10,000 items (signal clone cost) or ~100 concurrent WebSocket clients (broadcast fan-out).

## Rust Safety Assessment

| Area | Verdict |
|------|---------|
| No `unsafe` | Correct — no `unsafe` blocks anywhere in the 3 crates. |
| `unwrap()` usage | Present in IndexedDB operations (`serde_wasm_bindgen::to_value(&item).unwrap()`). These are infallible in practice (Item/List are always serializable) but a `panic!` in WASM aborts the app with no recovery. Consider `.expect("...")` with context. |
| Error handling | Backend: proper `Result`/`anyhow` propagation. Frontend: `DbService` swallows errors silently (`let _ = db.transaction(...)`) — failures are logged but not surfaced to the user. |
| Type safety | `Mutation` enum enforces exhaustive matching across all 3 crates. Adding a variant is a compile-time breaking change — good. |
| `Clone` cost | `Mutation`, `Item`, `List` all derive `Clone`. Mutations are cloned at broadcast and sync boundaries. Acceptable but means every mutation allocates. |

## Conflict Resolution Assessment

**Strategy**: Last-Write-Wins (LWW) using `updated_at` millisecond timestamps.

**What's implemented**:
- Update mutations carry `updated_at` from the originating client
- `apply_to_items`/`apply_to_lists` copy mutation timestamp onto the entity
- Initial sync uses `merge_items_lww`/`merge_lists_lww` (server-newer wins, ties keep local)
- Live sync uses `item_mutation_wins_lww`/`list_mutation_wins_lww` (server-older skipped)

**Known limitations**:
- Clock skew between devices can cause incorrect ordering. No logical clocks (Lamport/vector).
- Concurrent edits to different fields of the same item are not merged — last full mutation wins, potentially losing a concurrent title change when a completion change arrives.
- No conflict notification to the user.

**Verdict**: Adequate for single-user-multi-device. Insufficient for multi-user collaboration without additional work (per-field CRDTs or operational transform).

## Offline-First Assessment

| Capability | Status |
|-----------|--------|
| App loads offline | Works — service worker caches shell + assets |
| Item CRUD offline | Works — mutations update signals + IndexedDB |
| List CRUD offline | Works — individual list persistence via `AddList`/`UpdateList`/`DeleteList` |
| Pending mutations survive reload | Works — IndexedDB `pending_mutations` store |
| Sync on reconnect | Works — 5s periodic HTTP fallback |
| Immediate catch-up on reconnect | Missing — no HTTP sync triggered on WS reconnect |

## Maturity Assessment

| Dimension | Rating | Change from Prior Audit |
|-----------|--------|------------------------|
| Architectural maturity | Early beta | Improved (was: late prototype) |
| Single-device reliability | Reliable | Unchanged |
| Multi-device reliability | Functional with caveats | Improved (was: unreliable) |
| Sync robustness | 6/10 | Improved (was: 4/10) |
| Code quality | Good | Improved (dead code removed, tests added) |
| Test coverage | 58 tests | Improved (was: ~20) |
| Production readiness | Not ready | CORS + auth blockers remain |

## What to Protect

1. **Unified `Mutation` enum** — shared across all 3 crates, well-tested
2. **`Mutation::sort_by_dependency()`** — correct dependency ordering
3. **Dual-channel sync** (WS primary, HTTP fallback)
4. **LWW helpers** in shared crate — `merge_*_lww`, `*_mutation_wins_lww`
5. **Integration tests** in `sync_integration_test.rs`
6. **Actor pattern** in `DbService` and `SyncService`
