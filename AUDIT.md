# Technical Audit — February 2026

Codebase review after completion of Phases 1–4 (correctness, offline reliability, conflict resolution, dead code removal), Phases 5.2–5.4 (sync hardening), and Phases 7.3–7.4 (structured logging, OpenAPI). Based on 67+ commits, all source files (~8,800 LOC), and 59 passing tests.

## Executive Summary

The core architecture is solid: unified idempotent mutations, dual-channel sync, LWW conflict resolution, and actor-based IndexedDB access. The codebase has no `unsafe` code and passes clippy with `-D warnings`. All critical correctness bugs from prior audits are fixed with regression tests.

**The remaining risks are security (unenforced auth, open CORS) and operational (no graceful degradation for clock skew, whole-item LWW). The app is reliable for single-user multi-device use. It is not production-ready for multi-user scenarios.**

## Strengths

| Area | Assessment |
|------|------------|
| **Unified mutation system** | 9 idempotent variants, dependency-sorted, shared across all 3 crates. Single source of truth for all state changes. Best architectural decision in the codebase. |
| **Dual-channel sync** | WebSocket primary with exponential backoff (1s→30s cap). HTTP fallback every 5s. Immediate HTTP catch-up on WS reconnect. Broadcast overflow triggers ResyncRequired. |
| **LWW conflict resolution** | `merge_*_lww` for initial sync, `*_mutation_wins_lww` guards for live sync. Timestamps carried through all update mutations. |
| **Offline-first** | Full IndexedDB persistence for items, lists, and pending mutations. Mutations survive browser close and sync on reopen. Network online/offline events trigger instant sync. |
| **FK safety** | SQLite FK enforcement explicit. Tombstones prevent list resurrection. Cascade deletes work. Integration tests verify both. |
| **Test coverage** | 59 tests across 3 crates covering LWW, dedup, reorder, merge, FK ordering, idempotency, cascade, sync errors, serialization, and offline pipeline. |
| **Zero unsafe** | No `unsafe` blocks anywhere. No `#[allow(dead_code)]` suppressions. |
| **Observability** | Request ID propagation, structured tracing spans, WS client count and mutation count metrics, broadcast queue pressure warnings at 500+ depth. |
| **Release logging** | `log_debug!` macro compiles to no-op in release builds — zero runtime cost. |

## Open Risks

### High Severity

| # | Risk | Impact | Location |
|---|------|--------|----------|
| H1 | **Auth not enforced on data endpoints** | Anyone with network access has full read/write to all lists and items. The capability token system (350 LOC in `capability.rs`, token CRUD endpoints, IndexedDB token storage) exists but is never checked on data routes. | `main.rs` routes, `handlers.rs` |
| H2 | **CORS always allows Any** | `CorsLayer::new().allow_origin(Any)` is hardcoded. `Config.cors_origins` is parsed, logged, and silently ignored. Any origin can hit the API. Combined with H1, this means any website can read/write all data. | `main.rs:~60` |

### Medium Severity

| # | Risk | Impact | Location |
|---|------|--------|----------|
| M1 | **Whole-item LWW** | Concurrent edits to different fields of the same item (e.g., one device changes title while another marks complete) will lose one edit. There is no per-field merge. | `shared/src/lib.rs` apply methods |
| M2 | **Wall-clock LWW without logical clocks** | Devices with skewed clocks will produce incorrect conflict resolution. A device 5 minutes behind will always lose to a device 5 minutes ahead, regardless of actual edit order. No Lamport or vector clocks. | `shared/src/lib.rs` LWW helpers |
| M3 | **`Closure::forget()` in SortableJS setup** | `item_list_view.rs` calls `Closure::forget()` for the SortableJS `onEnd` callback. This leaks one closure per component mount. Negligible in practice (one per navigation to a list view) but technically unbounded over very long sessions. | `item_list_view.rs:~170` |
| M4 | **`Closure::forget()` for network listeners** | `store.rs` leaks two closures for `online`/`offline` event listeners. These are created once at app startup and intentionally kept alive for the app lifetime, so this is correct usage, but it means the closures are never freed. | `store.rs` |
| M5 | **`sequence_number` resets on reload** | Starts at 0 each browser session. Currently unused for ordering (only carried in WsMessage), but would silently break if used for causal ordering in the future. | `store.rs` |
| M6 | **No user-visible error surface** | `failed_mutations` signal tracks non-retriable errors but nothing in the UI reads it. The user has no way to know a mutation was permanently rejected (e.g., FK violation from a deleted list). | `store.rs`, no component reads `failed_mutations` |

### Low Severity

| # | Risk | Impact | Location |
|---|------|--------|----------|
| L1 | **Deployment file drift** | `deployment/grab-anything.service` and `Caddyfile` are reference copies. `deploy.sh` generates the actual files inline via SSH. The checked-in copies may fall behind. | `deployment/`, `deploy.sh` |
| L2 | **`STATIC_FILES_PATH` mismatch** | Backend defaults to `../frontend/dist`. Deploy puts frontend at a different path. Works because Caddy serves static files directly, but the backend's `ServeDir` fallback points to a nonexistent directory on the server. | `deploy.sh`, `config.rs` |
| L3 | **6.5 MB WASM binary** | Release build with `opt-level = 'z'` + LTO + `wasm-opt -Oz` produces a 6.5 MB `.wasm` file. No tree-shaking audit. `indexed-db` (0.4) and `gloo-net` contribute unknown amounts. Caddy serves with zstd/gzip/br compression, so transfer size is smaller, but initial parse time on low-end mobile devices may be noticeable. | `crates/frontend/dist/` |
| L4 | **SortableJS loaded from CDN** | `Sortable.min.js` (v1.15.6) loaded from `cdn.jsdelivr.net`. If CDN is down or blocked, drag-and-drop breaks. No local fallback. Pinned version is good, but SRI hash is not set. | `index.html` |
| L5 | **`unwrap()` in IndexedDB serialization** | `serde_wasm_bindgen::to_value(&item).unwrap()` in `db_service.rs`. Infallible in practice (Item/List are always serializable) but a panic in WASM aborts the entire app with no recovery. Should use `.expect()` with context at minimum. | `db_service.rs` |

## WASM Performance Assessment

### Binary Size

| Metric | Value |
|--------|-------|
| `.wasm` (uncompressed) | 6.5 MB |
| `.js` glue | 69 KB |
| Profile | `opt-level = 'z'`, LTO, `codegen-units = 1`, `panic = 'abort'` |
| Post-processing | `wasm-opt -Oz --strip-debug` |

**Verdict**: Configuration is correct for size optimization. The 6.5 MB uncompressed size is typical for a Leptos app with IndexedDB + WebSocket dependencies. Transfer size with Brotli compression is likely ~1.5-2 MB. A `twiggy top` analysis would identify whether any single dependency contributes disproportionately.

### Runtime Performance

| Area | Assessment |
|------|------------|
| **Reactive updates** | Leptos signals are fine-grained. `items.get()` and `lists.get()` return full `Vec` clones on every access — O(n) per render cycle. Acceptable for to-do list scale (< 1,000 items). |
| **IndexedDB I/O** | Actor pattern serializes all DB operations through a single channel. No batching — each mutation triggers a separate IndexedDB transaction. Adequate for current scale. Would need batching at > 100 mutations/second. |
| **SortableJS FFI** | One `wasm_bindgen` call per drag event. Clean boundary. No hot-path FFI. |
| **WebSocket** | Text-mode JSON. Binary encoding (MessagePack/CBOR) would reduce bandwidth ~40% but adds complexity for marginal benefit at current message rates. |
| **Sync payload** | Full mutation objects sent every 5s even when empty queue (periodic sync fires regardless). Minor waste but not a bottleneck. |

**Not a bottleneck today.** Architecture would need rethinking at ~10,000 items (signal clone cost, IndexedDB scan time) or ~100 concurrent WebSocket clients (broadcast fan-out, SQLite write contention).

## Rust Safety Assessment

| Area | Verdict |
|------|---------|
| **`unsafe`** | None. Zero `unsafe` blocks across all 3 crates. |
| **`unwrap()`** | Present in IndexedDB serialization (see L5). Backend uses proper `Result`/`anyhow` propagation throughout. |
| **Error handling** | Backend: correct `Result` propagation with typed `ApiError`. Frontend: `DbService` swallows some errors (`let _ = ...`) — failures are logged in debug builds via `log_debug!` but invisible in release. |
| **Type safety** | `Mutation` enum enforces exhaustive matching. Adding a variant is a compile error across all 3 crates. |
| **Clone cost** | `Mutation`, `Item`, `List` all derive `Clone`. Mutations are cloned at broadcast, sync, and pending-queue boundaries. Each clone allocates. Acceptable at current scale. |
| **Panic safety** | `panic = 'abort'` in release profile. Any panic in WASM kills the app instantly with no recovery. All panickable code paths should be audited (see L5). |

## Conflict Resolution Assessment

**Strategy**: Last-Write-Wins (LWW) using `updated_at` millisecond timestamps from device wall clocks.

**Implemented**:
- Update mutations carry `updated_at` from the originating client
- `apply_to_items`/`apply_to_lists` copy mutation timestamp onto the entity
- Initial sync: `merge_items_lww`/`merge_lists_lww` (server wins if strictly newer, ties keep local)
- Live sync: `item_mutation_wins_lww`/`list_mutation_wins_lww` (server mutation applied only if its timestamp is strictly greater)

**Limitations**:
- **M1**: Whole-item granularity. No per-field merge.
- **M2**: Wall-clock dependent. No logical clocks.
- No conflict notification to the user.

**Verdict**: Adequate for single-user-multi-device. Insufficient for multi-user collaboration without per-field CRDTs or operational transform.

## Offline-First Assessment

| Capability | Status |
|-----------|--------|
| App loads offline | Works — service worker caches shell + assets |
| Item CRUD offline | Works — mutations update signals + IndexedDB |
| List CRUD offline | Works — individual list persistence via AddList/UpdateList/DeleteList |
| Pending mutations survive reload | Works — IndexedDB `pending_mutations` store |
| Sync on reconnect | Works — immediate HTTP sync triggered on WS reconnect |
| Network change detection | Works — `online`/`offline` events trigger instant sync |
| Broadcast overflow recovery | Works — ResyncRequired message triggers HTTP catch-up |

## Maturity Rating

| Dimension | Rating |
|-----------|--------|
| Architectural maturity | Early beta |
| Single-device reliability | Reliable |
| Multi-device reliability | Functional (LWW caveats apply) |
| Sync robustness | 8/10 |
| Code quality | Good (zero clippy warnings, no dead code) |
| Test coverage | 59 tests across 3 crates |
| Security posture | Not production-ready (H1 + H2) |
| Observability | Good (request IDs, structured logging, metrics) |

## What to Protect

1. **Unified `Mutation` enum** — shared across all 3 crates, well-tested
2. **`Mutation::sort_by_dependency()`** — correct dependency ordering
3. **Dual-channel sync** (WS primary with backoff, HTTP fallback, reconnect catch-up, overflow recovery)
4. **LWW helpers** in shared crate
5. **Integration tests** in `sync_integration_test.rs`
6. **Actor pattern** in `DbService` and `SyncService`
7. **`log_debug!` macro** — zero-cost release logging
