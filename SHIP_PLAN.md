# Ship Plan — Path to Public Deployable

> **Historical document.** Written in May 2026 to plan Phase 6.2–6.6, all of which have since shipped; everything below describes the tree as it was
> then and is kept for context only. It was **not** updated afterwards and contains claims
> that are now false (in particular about auth enforcement and CORS). For the current
> state see [AUDIT.md](./AUDIT.md) (re-verified 2026-09-12) and [CLAUDE.md](./CLAUDE.md).

> Concrete plan to take grab-anything from its current state to a public-internet-safe deployment.
> Status of the in-flight pieces: see [STATUS.md](./STATUS.md).
> Background: phases referenced here are defined in [PLAN.md](./PLAN.md).

## Goal

Deploy grab-anything to `https://grabanything.technicallyrural.com` (or any chosen domain) such that:

- Every data endpoint requires a capability token.
- WebSocket connections require token-based authentication.
- CORS is restricted to the deployed origin.
- Existing devices can still bootstrap themselves into the new auth model.

The single-user "trust the URL" tier is already deployable and is not the goal here.

## Scope

| In scope | Out of scope (deferred) |
|----------|------------------------|
| Phase 6.2 backend HTTP token enforcement | Per-field LWW (Phase 9.4) |
| Phase 6.3 backend WebSocket auth | Smart lists, due dates (Phase 9.x) |
| Phase 6.4 frontend WS auth + 403 handling | Logical clocks (M2 in AUDIT) |
| Phase 6.5 share-link UX | Push notifications |
| Phase 6.6 strict CORS | Rate limiting (post-deploy) |
| Phase 7.2 deploy-cycle hygiene | WASM size optimisation |

## Sequenced Work

The order matters. Steps that change wire format must land *together* on backend and frontend, otherwise an in-flight client breaks.

### Step 0 — CI hygiene (5 min)

**Why first**: rust 1.95.0 introduced two `collapsible_match` errors in `shared/src/lib.rs:140,176`. CI is currently red on push because of `-D warnings`. Land this first so subsequent commits stay green.

- [ ] Convert `Mutation::ListAdd(list) => { if !lists.iter().any(...) { ... } }` to a match guard `Mutation::ListAdd(list) if !lists.iter().any(...) => { ... }`.
- [ ] Same for `Mutation::ItemAdd`.
- [ ] Verify `cargo clippy --workspace --all-targets --all-features -- -D warnings` passes.

### Step 1 — Land Phase 6.2 + 6.3 backend (already on disk)

**Why before frontend**: tests are passing (40 backend, 138 workspace total). The diff is reviewable but uncommitted. Get it into the history.

- [ ] Stage all currently uncommitted backend files + `Cargo.lock` + the two new test files.
- [ ] Single commit "Implement Phase 6.2 + 6.3: capability token enforcement on HTTP and WebSocket endpoints". Splitting the diff buys little — `handlers.rs` mixes both phases and the tests cross-reference shared types.
- [ ] Confirm `cargo test --workspace` reports 138 pass.

After this commit the backend rejects unauthenticated HTTP requests and closes WebSocket connections that don't send `WsMessage::Auth` within 5 s. **The current frontend will degrade to HTTP-only sync** — this is the trigger to land Step 2 immediately.

### Step 2 — Frontend WS auth handshake (Phase 6.4 partial)

**Why next**: closes the "WS sync silently broken" gap from Step 1. Pure frontend change.

#### 2.1 Add `load_all_tokens` to db_service

- [ ] Add `LoadAllTokens(mpsc::UnboundedSender<Vec<StoredToken>>)` to `DbRequest`.
- [ ] Implement the request handler: open a read transaction on `tokens`, use `get_all_keys`/cursor to enumerate every entry, deserialize each `StoredToken`, send back the `Vec`.
- [ ] Add `pub fn load_all_tokens(&self, callback: impl FnOnce(Vec<StoredToken>) + 'static)` mirroring the existing `load_lists` pattern.

#### 2.2 Make tokens available to WebSocketService

- [ ] Add a `RwSignal<Vec<String>>` for known tokens to `ItemStore` (call it `known_tokens`).
- [ ] At store init, `db.load_all_tokens(...)` and populate the signal.
- [ ] After a bootstrap token mint succeeds (`store.rs:1008`), append the new token to the signal.

#### 2.3 Send Auth message on WS open

- [ ] Change `WebSocketService::new` to take a `tokens_provider: impl Fn() -> Vec<String> + Clone + 'static`.
- [ ] In `connect_impl`, immediately after `WebSocket::open` succeeds, build `WsMessage::Auth { tokens: tokens_provider() }` and write it. Log success/failure.
- [ ] Add a `WsMessage::AuthAck { subscribed_lists }` arm to the receive `match` — log the count for debugging.
- [ ] In `store.rs`, pass `move || known_tokens.get_untracked()` as the provider.

#### 2.4 403 handling on HTTP

- [ ] On `SyncError::TokenAuthenticationFailed`, the store currently swallows it. Add minimal handling: log, mark the failed mutation as non-retriable (already happens in `SyncService`), and surface to `failed_mutations`.

### Step 3 — Strict CORS (Phase 6.6, was 5.1)

**Why now**: trivial change, a precondition for browser-based public access from a known origin.

- [ ] In `crates/backend/src/main.rs` where `CorsLayer::new().allow_origin(Any)` is hardcoded:
  - If `Config.cors_origins` parses to `["*"]`, keep `AllowOrigin::any()`.
  - Otherwise parse comma-separated list to `Vec<HeaderValue>`, use `AllowOrigin::list(...)`.
  - Always allow `Authorization` and `Content-Type` headers.
- [ ] Add an integration test: a non-whitelisted origin gets no CORS headers (or 403 if we go strict).
- [ ] Set `CORS_ORIGINS=https://grabanything.technicallyrural.com` in `deploy.sh`'s `.env` block.

### Step 4 — Share-link UX (Phase 6.5)

**Why**: this is the actual user-facing reason auth exists. Without it, multi-device requires SSH-ing in to mint tokens.

#### 4.1 Backend: token info endpoint

- [ ] `GET /api/tokens/info?token=TOKEN` → `{ list_id, list_name, permission }` if valid, 403 otherwise. The list_name comes from joining `share_tokens` to `lists`. (Verify a similar endpoint isn't already there before adding.)

#### 4.2 Frontend: Share button

- [ ] On the dashboard list card, add a "Share" button that:
  1. Loads the user's current write token for that list.
  2. POSTs to `/api/lists/{id}/tokens` with permission `write` to mint a new token.
  3. Builds `https://app/join/{new_token}` and copies to clipboard via `navigator.clipboard.writeText`.
  4. Shows a toast confirmation.

#### 4.3 Frontend: Join route

- [ ] Add `/join/:token` to the Leptos router.
- [ ] Component fetches `/api/tokens/info?token=...`.
- [ ] If valid, shows "Join '{list_name}' as {permission}? [Accept] [Cancel]".
- [ ] On Accept: save token to IndexedDB, push to `known_tokens`, navigate to `/list/{list_id}`. The next WS reconnect picks up the new token (or — bonus — explicitly cycle the WS now).
- [ ] If invalid: show error.

### Step 5 — Bootstrap migration for existing instance

**Why**: the deployed instance has no tokens; once Step 1 hits prod, every existing client 403s.

- [ ] Add `BOOTSTRAP_AUTH=off` env var that skips `ExtractToken` and reverts to legacy behaviour. Default `on` for safety.
- [ ] On first deploy: set `BOOTSTRAP_AUTH=off`, deploy, mint a write token via the existing `POST /api/lists/{id}/tokens/bootstrap` flow from each device, flip env var to `on`, restart.
- [ ] Document the procedure in `deployment/README.md` (new file).

Alternative: skip the env var, write a one-shot migration that mints a token row for the default list, surface the token via systemd journal, copy/paste into each device's IndexedDB by hand. Less code, more friction. Decide based on how many devices are involved.

### Step 6 — Deploy-cycle hygiene (Phase 7.2)

- [ ] `deploy.sh` writes the systemd unit inline; `deployment/grab-anything.service` is a stale reference. Either remove the file or have `deploy.sh` `scp` it instead of inlining.
- [ ] Same for `Caddyfile` — currently a manual merge step. Acceptable but document the merge.
- [ ] `STATIC_FILES_PATH` in the generated `.env` is wrong on the server (Caddy serves the static files; backend's `ServeDir` fallback never fires). Either fix the path or remove the fallback.
- [ ] Add a deploy smoke test: after deploy, curl `https://$DOMAIN/api/health` (does it exist? if not, add) and assert 200.

### Step 7 — End-to-end verification

- [ ] Run `./deploy.sh` against a staging instance (or the prod box with `BOOTSTRAP_AUTH=off`).
- [ ] Verify on a fresh browser:
  - Visit `https://$DOMAIN/`, see empty dashboard.
  - Create a list, add items.
  - Reload the page; data persists.
  - Open DevTools → Application → IndexedDB → tokens; one StoredToken present.
  - Open second browser via `/join/{token}`; sees same list, edits sync in real-time.
  - Throttle network → offline; edit; restore network → mutation flushes.
- [ ] Flip `BOOTSTRAP_AUTH=on`, restart, verify all flows still work.

## Sign-off Criteria

Ready to call it deployable when:

1. `cargo clippy --workspace --all-targets --all-features -- -D warnings` passes.
2. `cargo test --workspace` passes.
3. CI green on master.
4. From a fresh browser, no list is reachable without a token.
5. From a non-whitelisted origin (test from `localhost:8081` or via curl with `Origin:` header), CORS rejects.
6. Two browsers sharing a list see real-time updates over WebSocket.
7. Killing the backend, editing offline, restarting backend, replays mutations.

## Risks and Mitigations

| Risk | Mitigation |
|------|-----------|
| Step 1 lands before Step 2; users on the live URL see WS broken for 5 s, then HTTP-only sync. | Land 1 + 2 in the same release. If they must be split, deploy frontend first (it tolerates an old backend that ignores `Auth`) — but verify forward compatibility, since `WsMessage` is a tagged enum and an unknown variant would fail to deserialize on an old backend. |
| Bootstrap migration locks out existing devices. | Use `BOOTSTRAP_AUTH=off` env-var pattern; document the device-by-device token import. |
| WS auth tokens leak via logs/URL. | Log only token lengths or first 4 chars. Avoid logging the full Auth message body. The query-param `?token=…` form is acceptable for WS handshakes (browsers don't expose custom WS headers) but means tokens may appear in proxy logs — mitigate with TLS and trusted Caddy. |
| New `tokens` IndexedDB store needs migration on existing browsers. | Schema is already at v5 with the `tokens` store. No migration needed for clients that have visited since Phase 6.x design landed. Fresh installs work natively. |
| Clock skew causes LWW to lose edits. | Out of scope. Documented in AUDIT.md M2. Track separately. |

## What This Doesn't Solve

- Rate limiting (no protection against a misbehaving token holder filling the DB).
- Per-field LWW (concurrent title + completed edits to the same item still lose one).
- Token revocation UI (endpoint exists, frontend has no button).
- Push notifications.

These are documented in AUDIT.md and PLAN.md Phase 8/9. Not blockers for first public deploy; revisit after.

## Estimate

| Step | Estimate |
|------|----------|
| 0. Clippy fix | 5 min |
| 1. Land 6.2/6.3 backend | <1h (review + commit) |
| 2. Frontend WS auth | half day |
| 3. Strict CORS | <1h |
| 4. Share-link UX | full day |
| 5. Bootstrap migration | half day |
| 6. Deploy hygiene | <1h |
| 7. E2E verification | half day |

**Total**: ~3 focused days from current state to first production deploy.
