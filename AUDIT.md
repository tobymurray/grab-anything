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
| `cargo check -p frontend --all-targets --target wasm32-unknown-unknown` | **failed** at the start of the day (two `E0063` errors in `store.rs` test code, invisible to CI) — fixed in W5 |
| `cd e2e && npx playwright test` | 38 tests, Firefox only at the start of the day; see the W5 row above for the current state |
| Dependencies | all latest stable (sqlx 0.9, axum 0.8, leptos 0.8, tower-http 0.7, Playwright 1.63) |

## Executive summary

> Update, 2026-09-13: W1 through W5 have landed since this audit was written. Rows
> below are struck through where closed and say what closed them; the original text is
> kept so the "before" is on record. W2 was implemented after approval against the
> design in [W2_PLAN.md](./W2_PLAN.md) (server sequence cursors, snapshot-first bootstrap,
> compaction, string positions); the server-side LWW guard proposed there is still
> awaiting a separate decision.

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
| R1a | ~~**Unauthenticated, unthrottled list creation.**~~ **Fixed (W1).** Per-client rate limiter (`rate_limit.rs`): 60/min on `POST /api/lists`, bootstrap token minting and WS upgrades; 600/min on other `/api` routes; 16 KiB body limit (2 MiB on `/api/sync`); names/titles capped at 1,000 chars; positions must be finite. | Before: 100 sequential `POST /api/lists` → 100 × `200`. After: 60 × `200`, 40 × `429` with `Retry-After`. Body size was already bounded at Axum's 2 MiB default (20 MB → `413`), so the brief's "no body limit anywhere" was wrong in letter. `tests/hardening_test.rs`. | ~~High~~ Closed |
| R1b | ~~**`BOOTSTRAP_AUTH=off` mode is broken for HTTP.**~~ **Fixed (W1).** Bypass mode now returns every list/item and accepts mutations for any list; `deploy.sh` defaults fresh deploys to `on`. | Before: with `BOOTSTRAP_AUTH=off`, `GET /api/lists` → `[]`, `POST /api/sync` → `403`. After: covered by `bypass_mode_sync_and_reads_work_without_tokens`. | ~~High~~ Closed |
| R1c | ~~**A list created in the UI never reaches the server when auth is on.**~~ **Fixed (W1).** `ItemStore::ensure_token` registers a token-less local list (`POST /api/lists`, idempotent) and mints its bootstrap token before the first sync for that list; startup fetches state per stored token instead of one unauthenticated `GET /api/lists`. | Before (WebKit e2e trace): `403 GET /api/lists`, `403 POST /api/sync`, `404 POST /api/lists/{id}/tokens`. After: `e2e/tests/list-bootstrap.spec.ts` asserts the list and its items are readable through the minted token. | ~~High~~ Closed |
| R1d | ~~**One pending queue, one token, many lists.**~~ **Fixed (W1).** `sync_round` groups the pending queue by `list_id()` and syncs each group with its own token and its own `last_sync`; only the failing group moves to `failed_mutations`. | `store.rs::sync_round`, `group_by_list`; e2e `offline edits across two lists sync per list when back online`. | ~~High~~ Closed |
| R1e | **Tokens in URLs.** ~~Sync and share-mint tokens were sent as `?token=` and the request span logged the full URI, so every write token landed in the backend log.~~ **Fixed (W1):** the frontend sends `Authorization: Bearer` everywhere; the span logs the path only (`router::loggable_uri`). **Fixed (2026-11-14):** `?token=` is no longer accepted anywhere; share links are `/join#<token>` (fragment, never sent to the server or as a referrer), the join page calls `/api/tokens/info` with the bearer header and strips the fragment from the address bar. Previously `/join/<token>` landed in Caddy's access log. | `auth_integration_test::test_get_lists_query_param_token_is_rejected`; e2e `list-bootstrap.spec.ts` asserts no request URL contains the share token. | ~~Medium~~ Closed |
| R1f | ~~**Revocation is self-only.**~~ **Fixed (2026-09-13).** A write-token holder can enumerate a list's tokens (`GET /api/lists/{id}/tokens`, metadata only) and revoke any of them by id (`DELETE /api/lists/{id}/tokens/{token_id}`); the list view's "Access" panel exposes both. Revocation, expiry, unknown tokens and list deletion are distinguishable to clients via `errcode`, and tokens survive list deletion so a deletion is reported as `LIST_DELETED`. Share links now expire (7-day default from the dashboard; 1 h–30 d or never from the Access panel) and a past `expires_at` is rejected at mint time. | `tests/list_lifecycle_test.rs`, `access_panel.rs`. | ~~Medium~~ Closed |
| R1g | ~~**Bootstrap claim window.** Between `POST /api/lists` and the first `POST /api/lists/{id}/tokens`, anyone who knows the list id can mint a write token. Ids are UUIDv7 (74 random bits) so guessing is infeasible, but `/list/<id>` URLs are visible and any list that exists with zero tokens is claimable forever.~~ **Fixed (2026-12-25).** The client generates the first token and `POST /api/lists` stores it with the list in one transaction (`Database::register_list`); the separate mint endpoint is gone, and an existing id with any other token gets 409. | `hardening_test::nobody_else_can_claim_a_list_by_its_id`, `concurrent_claims_of_one_id_have_one_winner`; e2e `a list whose registration response is lost still gets its token`. | ~~Medium~~ Closed |
| R1h | **WebSocket resource limits.** ~~Message/frame sizes were tungstenite defaults (64 MiB / 16 MiB).~~ **Partly fixed (W1):** 256 KiB message/frame cap; upgrades count against the unauthenticated rate limit. **Fixed (2026-12-25):** 50 open connections per client (`WS_MAX_CONNECTIONS_PER_CLIENT`); the server pings and closes sockets silent for 90 s. | `rate_limit.rs::ConnectionLimiter`, `ws_auth_test.rs`. | ~~Low~~ Closed |
| R1i | ~~**No input validation.**~~ **Fixed (W1).** `shared::validate_text` / `validate_position` / `Mutation::validate`, enforced on every HTTP write, `/api/sync`, and inbound WS mutations; the frontend sanitises input before queueing. | `tests/hardening_test.rs`, shared unit tests. | ~~Medium~~ Closed |
| R1j | ~~**A read token could write over the WebSocket.**~~ **Fixed (2026-12-25).** The handshake kept only list ids and dropped the permission, so a read-link holder could edit items or delete the list. Inbound mutations now need a write token for their list. | `tests/read_only_test.rs::a_read_token_cannot_write_over_the_websocket`. | ~~High~~ Closed |
| R1k | ~~**Forged `list_id` reached other lists' items.**~~ **Fixed (2026-12-25).** Handlers authorized the `list_id` a mutation names, but the SQL matched the item by id alone. With a write token for any list (anyone can create one) and an item id (a read token reveals them), an attacker could change or delete items in another list, over HTTP or WebSocket. `apply_mutation` now rejects a change to an item that is in another list. | `a_write_token_for_one_list_cannot_change_another_lists_items`. | ~~High~~ Closed |
| R1l | ~~**Revocation and expiry did not reach open sockets.**~~ **Fixed (2026-12-25).** Tokens were verified only at the handshake; they are now verified on every use. | `revoking_a_token_cuts_off_its_open_socket`. | ~~Medium~~ Closed |
| R1m | ~~**Read-only share links did not work.**~~ **Fixed (2026-12-25).** `POST /api/sync` required `write` even to pull, and the client took the 403 for a revocation, so a sharee saw an untitled list, without its existing items and with every edit control. Read tokens can now pull, and the client has a read-only mode. | `e2e/tests/read-only.spec.ts`. | ~~High~~ Closed |
| R1n | ~~**A device kept only one token per list.**~~ **Fixed (2026-12-26).** Accepting an expiring write link replaced a permanent read link, so the device lost the list when the write link expired. It now keeps every token and falls back to the next best one when the server refuses the one in use. | `list_tokens.rs`; e2e `read-only.spec.ts`, "Several links for one list". | ~~Low~~ Closed |

### Sync correctness and scale

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R2 | ~~**Mutation log grows without bound; sync is O(lifetime).**~~ **Fixed (W2, 2026-09-13).** Per-list server sequence cursors replace timestamps; a client with no cursor gets a snapshot, not history; `Database::compact` drops superseded updates and operations on deleted targets after 10 minutes and everything past `MUTATION_RETENTION_DAYS`, raising `lists.compaction_floor` so a stale cursor gets `reset: true` plus a snapshot. Cursors persist in `localStorage`. | `tests/sync_protocol_test.rs`; e2e `a reload resumes from the stored cursor`. | ~~High~~ Closed |
| R3 | ~~**`f64` positions exhaust.**~~ **Fixed (W2, 2026-09-13).** Positions are string order keys (`shared::fractional`, rocicorp fractional-indexing ported, with property tests); `key_between` always succeeds. Existing numeric rows are converted on startup. Wire, SQLite and IndexedDB shapes changed under the no-users guarantee (IndexedDB v6 clears local stores). | `crates/shared/src/fractional.rs`. | ~~Medium~~ Closed |
| R4 | **LWW on `updated_at`.** ~~Whole-entity: completing an item on one device and renaming it on another lost one of the two.~~ **Narrowed (2026-12-25):** an item's title, completion, notes and position each carry their own timestamp (`Item::field_times`, `items.*_updated_at`) and resolve independently in `Mutation::apply_to_items`, `Database::apply_mutation` and `Item::merge_newer_fields`. **Still open:** two devices editing the *same* field offline keep only the later edit, which matters most for notes; lists still resolve as a whole. Since 2026-09-14 a device stamps `max(now, seen + 1)` (`shared::next_updated_at`, `ItemStore::stamp`), so a lagging clock no longer loses every conflict against values it has already seen; skew still decides genuinely concurrent edits made before either device saw the other's. (Was M1 + M2.) | `shared` LWW helpers; e2e `an edit from a device whose clock is behind still wins`, `item-details.spec.ts`; `tests/item_fields_test.rs`. | Low |
| R5 | ~~**The server has no LWW guard.**~~ **Fixed (2026-09-13, approved separately).** Every update in `apply_mutation` is `UPDATE … WHERE id = ? AND updated_at < ?`: strictly newer wins, ties keep the row, the same rule the client applies. Stale updates are still logged so peers converge on them through their own guard. `replaying_the_log_with_the_client_rule_matches_the_server_state` checks that a client replay and a server snapshot agree. | `tests/sync_protocol_test.rs`. | ~~Medium~~ Closed |
| R5b | ~~**A deleted item could come back.**~~ **Fixed (2026-12-26).** Nothing refused a late or repeated `ItemAdd` (lost response, two tabs holding the same queued add). `deleted_items` now remembers each deletion for as long as its list exists. That is about 90 bytes per deletion and never pruned; a write-token holder can also add rows for ids that never existed, as they can add items. | `tests/deleted_item_test.rs`, `e2e/tests/deleted-item.spec.ts`. | ~~Medium~~ Closed |
| R6 | ~~Client `sequence_number` restarted every page load.~~ **Removed (W2):** ordering is now the server's per-list `list_seq`, carried in `WsMessage::Mutated` and used for gap detection. | | ~~Low~~ Closed |

### Offline

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R7 | ~~**Drag-to-reorder is offline-capable only by accident.**~~ **Fixed (W3).** SortableJS 1.15.6 is vendored at `public/vendor/Sortable.min.js` (SHA-384 verified against the old SRI hash, recorded in `public/vendor/README.md`), precached by the service worker, and `Sortable::new` is `catch`-guarded so a missing script degrades to reorder mode. | `index.html`, `service-worker.js`, `item_list_view.rs`. | ~~Medium~~ Closed |
| R8 | ~~Service worker regex-parsed one filename out of `index.html`.~~ **Fixed (W3).** It now unions a static list with every same-origin `<script src>`/`<link href>` in `index.html`, degrades to the static list instead of aborting install, and names the cache by a hash of the whole asset list. | `service-worker.js`. | ~~Low~~ Closed |

### Accessibility and touch

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R9 | **Accessibility.** ~~Zero `aria-*`, pointer-only reordering, iOS touch defects.~~ **Fixed (W4, 2026-12-25):** explicit reorder mode (per-row Move up/down and a polite live region; the focused row is never moved in the DOM, the others go around it, so a reorder by anyone keeps focus, selection and typing), labelled controls, focus rings, `aria-current` filters, `-webkit-touch-callout: none`, `touch-action: manipulation`, `100dvh`, `overscroll-behavior`. axe (WCAG 2.2 AA) runs in e2e. Item editing was `dblclick`-only; an item's summary is now a disclosure button that expands the row to edit its summary and notes or delete it, by touch or keyboard, and lists can be renamed (`title_editor.rs`). axe covers the dashboard, the list view, an expanded item and the undo toast; the join page and Access panel are not covered. | `e2e/tests/a11y.spec.ts`, `reorder-mode.spec.ts`, `item-details.spec.ts`, `focus-on-reorder.spec.ts`. | ~~Medium~~ Closed |

### Testing

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R10 | ~~wasm test target does not compile.~~ **Fixed (W5):** the two `ItemUpdateTitle` literals gained `list_id`/`updated_at`; CI's lint job now runs `cargo check -p frontend --all-targets --target wasm32-unknown-unknown`. | | ~~Medium~~ Closed |
| R11 | ~~Playwright runs Firefox only; no a11y assertions; `fuser` on macOS.~~ **Fixed (W5):** `firefox`, `webkit`, `chromium` projects; axe-core WCAG 2.2 AA checks; portable port cleanup (`lsof` on macOS). WebKit immediately exposed R1c (it reports failed resource loads as console errors; Firefox does not). Playwright's WebKit is still not real iOS Safari. | `playwright.config.ts`, `a11y.spec.ts`. | ~~Medium~~ Closed |
| R12 | ~~CI never runs the e2e suite or the wasm test target.~~ **Fixed (W5):** `e2e` job (backend build, Trunk, Node 22, Playwright with deps, artifacts on failure) and the wasm all-targets check in `lint`. | `.github/workflows/ci.yml`. | ~~Medium~~ Closed |

### Operational

| # | Risk | Evidence | Sev |
|---|------|----------|-----|
| R13 | No metrics endpoint, readiness probe distinct from `/health`, off-server backup (daily ones stay on the server, `deployment/README.md`), or migration tooling (schema is `CREATE TABLE IF NOT EXISTS` in `run_migrations`). Rate limiting exists since W1. | `main.rs`, `db.rs`. | Low |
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
describe the *dev* build. The shipped release bundle is under 1 MB and about 300 KB on the
wire. Any proposal to add a CRDT library must be costed against this, not 6.5 MB.

After W1/W3/W4 (per-list sync, validation, reorder mode, a11y, vendored SortableJS) the
release `.wasm` measured **781,944 B raw / 308,984 B gzip**; after W2 (fractional keys,
cursor protocol, snapshot merge) it is **790,993 B raw / 309,361 B gzip**. Plus 45 KB for
the vendored `Sortable.min.js` that previously came from a CDN.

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
