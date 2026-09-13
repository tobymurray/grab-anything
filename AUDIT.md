# Technical Audit — September 2026

Verified against the working tree at commit `6c99240` on **2026-09-12**. This supersedes the
February 2026 audit, which was roughly seven months stale and wrong about the security
posture (see "Corrections to the previous audit" below).

Method: every claim in this file was checked by reading the code or by running a probe
against a locally started `target/debug/backend`. Where a claim rests on a probe, the probe
is described so it can be repeated. Nothing here is inherited from earlier documents.

## Health snapshot

| Gate | Result on 2026-09-12 |
|------|----------------------|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | clean |
| `cargo test --workspace` | **138 passed** (backend 16 unit + 11 auth + 7 sync + 6 ws-auth; frontend 39; shared 59) |
| `cargo check -p frontend --all-targets --target wasm32-unknown-unknown` | **fails** — two `E0063` errors, `store.rs:1979` and `store.rs:1984` (`ItemUpdateTitle` missing `list_id`, `updated_at`). Invisible to CI, which only tests the native target |
| `cd e2e && npx playwright test` | 38 tests, Firefox only |
| Dependencies | all latest stable (sqlx 0.9, axum 0.8, leptos 0.8, tower-http 0.7, Playwright 1.63) |

## Executive summary

The architecture is sound and the security model is real: capability tokens are enforced
on every data endpoint and on the WebSocket, CORS is an allowlist, and auth is on by
default. The genuine risks are now (1) the edges of the auth model — an unauthenticated,
unthrottled list-creation endpoint, tokens carried in URLs that get logged, and a frontend
bootstrap flow that does not actually work when auth is on; (2) sync scalability and
ordering — an uncompacted mutation log and `f64` positions that exhaust; and (3) product
quality — drag-only reordering with zero accessibility affordances, a CDN dependency that
breaks the offline story, and a test suite that runs on the one browser engine users are
not having trouble with.

## Corrections to the previous audit

| Old ID | Old claim | Reality |
|--------|-----------|---------|
| H1 | "Auth not enforced on data endpoints" | **False.** `ExtractToken` is on `get_items`, `get_lists`, `create_item`, `update_item`, `delete_item`, `sync_mutations`; writes call `require_write`; `sync_mutations` rejects any mutation whose `list_id()` differs from the token's list. Probe: `GET /api/lists` without a token → 403; `POST /api/sync` without a token → 403. |
| H2 | "CORS always allows Any" | **False.** `main.rs` builds `AllowOrigin::list(configured)`; `Any` only when an origin is literally `*`, with a warning. |
| — | (not listed) WebSocket unauthenticated | **False.** `ws_auth_phase` runs a timed `Auth`/`AuthAck` handshake and filters broadcasts per list both ways. Covered by `tests/ws_auth_test.rs`. |
| M6 | No user-visible error surface | **Fixed** (`error_banner.rs`, commit `6b5dc85`). |
| L4 | SortableJS CDN without SRI | SRI hash added (`b0574bd`); the CDN dependency itself remains — see R7. |
| L5 | `unwrap()` in IndexedDB serialisation | Replaced with `expect` (`b0574bd`). |
| M3, M4 | `Closure::forget()` leaks | Unchanged; still negligible (one per list-view mount, two for network listeners). |
| M5 | `sequence_number` resets per session | Unchanged; still unused for ordering. Carried as R6. |

## Open risks

Severity is about consequence to a real deployment, not about how hard the fix is.

### Security and abuse

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R1a | **Unauthenticated, unthrottled list creation.** `POST /api/lists` takes no token by design (bootstrap) and there is no rate limit anywhere in the middleware stack, no cap on `name` length, and no cap on total lists. | Probe: 100 sequential `POST /api/lists` from one client → 100 × `200`. Body size *is* bounded: Axum's default `DefaultBodyLimit` (2 MiB) applies — a 20 MB body → `413`. So the earlier "no body limit anywhere" claim is wrong in letter, but 2 MiB per unauthenticated write is still far too generous. | High |
| R1b | **`BOOTSTRAP_AUTH=off` mode is broken for HTTP.** The bypass makes `ExtractToken` return a `TokenInfo` with `list_id = nil`. `sync_mutations` then rejects *every* mutation ("targets list X but token grants access to 0000…"), and `GET /api/lists` / `GET /api/items` return `[]`. Only the WebSocket path honours the bypass. `deploy.sh` writes `BOOTSTRAP_AUTH=off` on a fresh deploy. | Probe with `BOOTSTRAP_AUTH=off`: `POST /api/lists` → 200; `GET /api/lists` → `[]`; `POST /api/sync` with an `ItemAdd` → `403`. | High |
| R1c | **A list created in the UI never reaches the server when auth is on.** `ItemStore::new` fetches `GET /api/lists` *without* a token (403), so the "push local-only lists" branch (`sync_list_to_backend`) never runs. `create_list` queues a `ListAdd` and calls `POST /api/lists/{id}/tokens`; the token mint 404s because the list does not exist server-side, and the `ListAdd` sync 403s because there is no token. The 403 is classified non-retriable, so the batch is moved to `failed_mutations`. Net effect: UI-created lists (and their items) are local-only unless the instance runs with auth off — where R1b bites instead. | Code path: `store.rs` `fetch_lists` (no token), `create_list`, `sync_with_token`, `run_sync`. Endpoint behaviour confirmed by probe (`POST /api/lists/{unknown}/tokens` → 404). The e2e suite does not catch this: every test that asserts server state seeds its list through the API. | High |
| R1d | **One pending queue, one token, many lists.** `run_sync` sends the whole pending queue in one `POST /api/sync` scoped to the *first* mutation's list. Any mutation for another list makes the server 403 the entire batch, and a non-retriable error moves the *entire* batch to `failed_mutations`. Offline edits across two lists strand both. | `store.rs::sync_with_token`, `handlers.rs::sync_mutations`. | High |
| R1e | **Tokens travel in URLs and are logged.** The frontend sends the sync token as `?token=` (`sync_service.rs:322`) and the share-token mint as `?token=` (`store.rs:1273`). The request span in `main.rs:86` records `uri = %req.uri()`, so every raw write token lands in the backend log at `info`. Share links are `/join/<token>`, which browsers put in history and referrers. | Code reading. | High |
| R1f | **Revocation is self-only.** `DELETE /api/tokens/revoke?token=` revokes the token you present. There is no way to list a list's tokens or revoke a token you do not hold, so a leaked-but-unknown share token cannot be revoked short of deleting the list. `expires_at` exists but the frontend always mints with `null`. | `handlers.rs::revoke_list_token`, `store.rs::create_share_token`. | Medium |
| R1g | **Bootstrap claim window.** Between `POST /api/lists` and the first `POST /api/lists/{id}/tokens`, anyone who knows the list id can mint a write token. Ids are UUIDv7 (74 random bits) so guessing is infeasible, but `/list/<id>` URLs are visible and any list that exists with zero tokens is claimable forever. | Code reading. | Medium |
| R1h | **WebSocket resource limits are defaults.** No per-IP connection cap, no idle timeout, message/frame sizes are tungstenite defaults (64 MiB / 16 MiB). | `handlers.rs::websocket_handler`. | Medium |
| R1i | **No input validation.** `title` and `name` are unbounded strings; `position` accepts NaN/±inf (which then breaks every `partial_cmp().unwrap()` sort in `shared`). | `models.rs`, `shared/src/lib.rs`. | Medium |

### Sync correctness and scale

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R2 | **Mutation log grows without bound; sync is O(lifetime).** Nothing in `db.rs` compacts, prunes, or snapshots `mutations`. `/api/sync` returns every row with `timestamp > last_sync_timestamp`, and a fresh client (or one whose `last_sync_timestamp` is `None`) starts at 0. | `db.rs::get_mutations_since_unified_for_list`. | High |
| R3 | **`f64` positions exhaust.** `calculate_reorder_position` uses `(before + after) / 2.0`. Repeated insertion between the same two neighbours halves the gap each time; after ~52 halvings the midpoint equals a neighbour and ordering is undefined. | `shared/src/lib.rs`. | Medium (certain to happen, slow to happen) |
| R4 | **Whole-entity LWW on device wall clocks.** Two devices renaming the same item offline: one rename is lost. Clock skew decides conflicts. (Was M1 + M2.) | `shared` LWW helpers. | Medium |
| R5 | **The server has no LWW guard.** `apply_mutation` applies `ItemUpdateTitle` / `ItemSetComplete` / `ItemUpdatePosition` / `ListUpdate*` unconditionally. A device that reconnects after a long offline period can overwrite a newer server value with an older one; clients with the newer value ignore the broadcast (their guard wins), but every *fresh* client then reads the stale server state. | `db.rs::apply_mutation` — plain `UPDATE … WHERE id = ?`. | Medium |
| R6 | `sequence_number` restarts at 0 every page load; harmless today because nothing orders by it. | `store.rs`. | Low |

### Offline

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R7 | **Drag-to-reorder is offline-capable only by accident.** SortableJS loads from jsDelivr (`index.html:20`) and is the only dependency in no manifest or lockfile. The service worker's precache list omits it; the runtime cache-first handler catches it on the *second* online visit at best, and `activate` deletes every cache whose name differs from the current hash-derived one, so each deploy evicts it. `Sortable::new` has no `#[wasm_bindgen(catch)]`, so a missing `window.Sortable` throws across the WASM boundary. | `index.html`, `public/service-worker.js`, `item_list_view.rs:173`. | Medium |
| R8 | Service worker derives cache identity by regex-parsing `index.html` for Trunk's hashed filenames and pins `VERSION = 'v1'`. Brittle against any Trunk output change. | `service-worker.js::discoverAssets`. | Low |

### Accessibility and touch

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R9 | **No accessibility affordances at all.** Zero `aria-*`, zero `role=`, no visually-hidden utility, no live region. Reordering exists only as a pointer drag. Item editing is `dblclick` only, which collides with iOS double-tap-to-zoom. `.drag-handle` lacks `-webkit-touch-callout: none` so iOS long-press raises the callout mid-drag. `min-height: 100vh` ×4 in `style.css` overflows on iOS (large viewport). | `grep -c aria- crates/frontend/src -r` → 0. | High (excludes users) |

### Testing

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R10 | wasm test target does not compile (see health snapshot). | `E0063` ×2. | Medium |
| R11 | Playwright runs Firefox only; no WebKit or Chromium project; no accessibility assertions; `global-setup.ts` calls `fuser`, which does not exist on macOS (wrapped in try/catch, so port cleanup silently does nothing there). | `playwright.config.ts`. | Medium |
| R12 | CI never runs the e2e suite or the wasm test target. | `.github/workflows/ci.yml`. | Medium |

### Operational

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R13 | No rate limiting, metrics endpoint, readiness probe distinct from `/health`, database backup, or migration tooling (schema is `CREATE TABLE IF NOT EXISTS` in `run_migrations`). | `main.rs`, `db.rs`. | Low |
| L1 | Deployment file drift between `deployment/` and what `deploy.sh` writes inline. | unchanged | Low |
| L2 | `STATIC_FILES_PATH` default does not match the deploy layout; now warned at startup (`023dcfb`). | unchanged | Low |
| L3 | WASM bundle size — see below. | | Low |

## WASM bundle

Measured on 2026-09-12 with `trunk build --release` (profile: `opt-level = 'z'`, LTO,
`codegen-units = 1`, `panic = 'abort'`, then `wasm-opt -Oz --strip-debug`):

| Artifact | Size |
|----------|------|
| `frontend-*_bg.wasm` (release, uncompressed) | 722 KB |
| same, `gzip -9` | 285 KB |
| `frontend-*.js` glue | 70 KB |
| dev build `.wasm` (`trunk serve`, unoptimised) | 16.6 MB |

The February audit's "6.5 MB" and the modernisation brief's "already multi-megabyte" both
describe the *dev* build. The shipped release bundle is under 1 MB and under 300 KB on the
wire. Any proposal to add a CRDT library must be costed against **722 KB**, not 6.5 MB.

## What to protect

1. The unified `Mutation` enum and its idempotency. It is also a *storage* format (IndexedDB
   `pending_mutations`, schema v5) — changing its shape is a migration.
2. `Mutation::sort_by_dependency()`.
3. Dual-channel sync with reconnect catch-up and `ResyncRequired`.
4. The capability-token enforcement in `capability.rs` / `handlers.rs` and its tests.
5. The actor pattern in `DbService` / `SyncService`.
6. `log_debug!` (compiled out in release).

## Maturity rating

| Dimension | Rating |
|-----------|--------|
| Architecture | Solid; op-based, idempotent, dependency-ordered |
| Single-device reliability | Reliable |
| Multi-device reliability | Functional with LWW caveats (R4, R5) |
| Security posture | Enforced token model; edges open (R1a–R1i) |
| Offline | Items/lists yes; reordering no (R7) |
| Accessibility | None (R9) |
| Test credibility | Good unit/integration coverage; e2e narrow (R10–R12) |
