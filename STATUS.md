# Deployability Investigation — STATUS

> **Historical document.** Written 2026-05-06; everything below describes the tree as it was
> then and is kept for context only. It was **not** updated afterwards and contains claims
> that are now false (in particular about auth enforcement and CORS). For the current
> state see [AUDIT.md](./AUDIT.md) (re-verified 2026-09-12) and [CLAUDE.md](./CLAUDE.md).

> Living document. Continue from the **Investigation log** at the bottom; update findings inline.
> Last updated: 2026-05-06

## TL;DR

The project has been dormant since **2026-02-28** (~9 weeks). There is a large body of **uncommitted work** on disk that completes Phase 6.2 (HTTP token auth) and 6.3 (WebSocket auth) — including ~767 LOC of new tests. Tests pass, builds succeed.

**Two ship paths**:
1. **Personal / single-user**: ready today. Run `./deploy.sh` from a clean tree (after stashing or committing the uncommitted changes safely). Treat the URL as a secret.
2. **Public-internet safe**: needs Phase 6.4 frontend WS-auth + share-link UX (6.5) + strict CORS (6.6). The backend half is already written; the frontend half is the remaining work. Estimate: 1–2 days of focused work.

**Blocker that could surprise**: deploying the uncommitted backend *without* the matching frontend WS-auth will break real-time sync — the new `ws_auth_phase()` closes any client that doesn't send `WsMessage::Auth` within 5 s. Backend 6.2/6.3 and frontend 6.4 must ship as a unit.

## Project Snapshot

- **Last commit**: `7586f08` (2026-02-28) — `chore: bump rand 0.8 → 0.10`
- **Dormant**: ~9 weeks (Feb 28 → May 6, 2026)
- **Branch**: `master`, in sync with `origin/master`
- **Uncommitted**: ~412 LOC modified across 8 tracked files + 767 LOC of new untracked tests

## Build / Test Health (verified 2026-05-06)

| Check | Result |
|-------|--------|
| `cargo check --workspace` | ✅ clean |
| `cargo test --workspace` | ✅ **138 tests pass** (40 backend incl. 11 new auth + 6 new ws_auth, 39 frontend, 59 shared) |
| `cargo fmt --all -- --check` | ✅ clean |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | ❌ **2 errors** in `shared/src/lib.rs` |

### Clippy regression (CI blocker)

Toolchain bumped from whatever shipped previously to **rust 1.95.0**. Two new `collapsible_match` errors:

- `crates/shared/src/lib.rs:140` — `Mutation::ListAdd` arm with inner `if !lists.iter().any(...)`
- `crates/shared/src/lib.rs:176` — `Mutation::ItemAdd` arm with inner `if !items.iter().any(...)`

Suggested fix is to convert to match guards: `Mutation::ListAdd(list) if !lists.iter().any(|l| l.id == list.id) => { ... }`. The `_ => {}` catch-all already in the match means falling-through-on-guard-fail is a no-op (semantically equivalent).

CI uses `dtolnay/rust-toolchain@stable`, so a push will fail on the lint job. **Fix this before pushing the uncommitted work.**

## Uncommitted Work In Progress

This is **Phase 6.2 + 6.3 implementation, complete but uncommitted**. The PLAN.md diff flips both checkboxes from `[ ]` to `[x]`.

| File | Change | Phase |
|------|--------|-------|
| `crates/shared/src/lib.rs` | `WsMessage::Auth`/`AuthAck` variants; `Mutation::list_id()` extended to all list mutations | 6.3 |
| `crates/backend/src/state.rs` | `ws_auth_timeout` field, `new_with_auth_timeout()` ctor (5 s default, 200 ms in tests) | 6.3 |
| `crates/backend/src/capability.rs` | `ExtractToken` extractor (`Authorization: Bearer …` or `?token=…`) | 6.2 |
| `crates/backend/src/db.rs` | List_id resolution for item update/delete before logging; `get_mutations_since_unified_for_list` | 6.2 |
| `crates/backend/src/handlers.rs` | All data routes gated by `ExtractToken`, list-scoped; `ws_auth_phase()` waits for `Auth` and filters broadcast pairs | 6.2/6.3 |
| `crates/backend/Cargo.toml` | `tokio-tungstenite = "0.28"` dev-dep | 6.3 (tests) |
| `crates/backend/tests/auth_integration_test.rs` | **Untracked**, 473 LOC, 11 tests | 6.2 tests |
| `crates/backend/tests/ws_auth_test.rs` | **Untracked**, 294 LOC, 6 tests | 6.3 tests |
| `PLAN.md` | 6.2 and 6.3 checkboxes → `[x]` | bookkeeping |
| `Cargo.lock` | Regen | — |

**First action when resuming**: fix the two clippy lints, run `cargo clippy` clean, then commit as two logical commits (6.2 and 6.3). Do *not* discard.

## Frontend Phase 6.4 — partial

Searching the frontend reveals partial 6.4 work:

| Sub-task | Status | Evidence |
|----------|--------|----------|
| HTTP sync includes token (`?token=…`) | ✅ done | `frontend/src/sync_service.rs:322` |
| Token loaded per list_id from IndexedDB before sync | ✅ done | `store.rs::sync_with_token` |
| Bootstrap token created on list create + saved to IndexedDB | ✅ done | `store.rs:995–1015` |
| WS connect URL includes `?token=…` | ❌ **missing** | `ws_service.rs` has 0 references to token |
| Client sends `WsMessage::Auth { tokens: […] }` after connect | ❌ **missing** | `ws_service.rs` has 0 references to `Auth` |
| 403 handling clears bad token & redirects | partial | `SyncError::TokenAuthenticationFailed` exists & is non-retriable, but no UI redirect |

So frontend 6.4 is roughly half done. Critically, the WS auth piece is missing, which couples to the backend changes.

## Critical Coupling

**Deploying backend 6.2/6.3 alone breaks the frontend WebSocket.**

`ws_auth_phase()` in the new `handlers.rs` waits up to `ws_auth_timeout` (default 5 s) for the client to send `WsMessage::Auth { tokens: … }`. If it doesn't arrive, the connection is closed. Today's frontend never sends that message. Result: the frontend connects, gets dropped after 5 s, retries with backoff, repeat — and sync silently degrades to HTTP-only (5 s polling).

**Mitigation options:**
1. Land the frontend WS auth handshake before deploying backend.
2. Make auth opt-in (env-flag `WS_AUTH_REQUIRED=true`) so existing clients keep working until rolled out. Not currently implemented.
3. Stage the rollout: deploy frontend first (sends Auth, ignored by old backend), then deploy backend.

Option 3 is cleanest: shape the frontend to *always* send `Auth` if it has tokens; the *old* backend ignores unknown WsMessage variants if forward-compatible. Verify this before relying on it (the current `WsMessage` enum is `serde(tag = "type")`, untagged unknown variants will fail to deserialize — likely option 3 is **not safe without a forward-compat layer**).

## Path to Deployable

### A. Personal / single-user (already there)

The existing `deploy.sh` targets a Linode VPS, sets up systemd + Caddy with HTTPS, and works end-to-end — but only if you ship the *committed* tree (or commit the uncommitted backend work *and* land frontend 6.4 first; see Critical Coupling).

Caveats accepted at this tier:
- API is wide-open (no auth on data endpoints in committed tree). Anyone who finds the URL has full access.
- CORS allows all origins.
- No rate limiting.

### B. Multi-user / public internet (remaining work)

To safely expose this to anyone outside trusted devices:

| # | Item | Phase | Where | Estimate |
|---|------|-------|-------|----------|
| 0 | **Fix 2 clippy lints** in `shared/src/lib.rs` (CI blocker) | — | `crates/shared/src/lib.rs:140,176` | 5 min |
| 1 | **Commit Phase 6.2 + 6.3** (HTTP and WS token auth) | 6.2/6.3 | Already on disk; verify + commit | <1h |
| 2 | **Frontend WS auth handshake** — append `?token=…` to WS URL, send `WsMessage::Auth { tokens: all_stored }` after connect, handle `AuthAck` | 6.4 | `frontend/src/ws_service.rs`, `store.rs::start_websocket` | Half day |
| 3 | **Frontend 403 UX**: on `TokenAuthenticationFailed`, clear bad token, redirect home with toast | 6.4 | `store.rs`, new toast component | Half day |
| 4 | **Share-link UX**: dashboard "Share" button → POST authorized token, copy URL `https://app/join/{token}`. New `/join/:token` Leptos route shows accept dialog and saves token | 6.5 | `app.rs` (router), new `join_view.rs`, dashboard | Day |
| 5 | **Strict CORS** parsed from `CORS_ORIGINS` env (was 5.1) | 6.6 | `backend/src/main.rs:~60` | <1h |
| 6 | **Test full deploy cycle** end-to-end | 7.2 | `deploy.sh`, `deployment/*` | <1h |

**Bootstrap migration concern**: the deployed instance currently has no tokens. Once the migration to enforced auth lands, all existing clients will 403 until they obtain a token. Need a one-time mint-token-for-default-list path, either:
- Manual: SSH in, run a one-shot CLI to insert a bootstrap token row, then visit `/join/{token}` from each device.
- Code: gate token enforcement behind `AUTH_ENFORCEMENT=on` env var. Default off for the first deploy; flip on after every device has imported a token.

### C. Nice-to-haves before public exposure

- `STATIC_FILES_PATH` mismatch in `deploy.sh` (works because Caddy serves the static files; backend's `ServeDir` fallback points to a nonexistent path on the server but is never reached).
- SortableJS loaded from CDN with no SRI hash. Pin the integrity hash or self-host (Phase 8.4).
- M6: surface `failed_mutations` to the user via toast (currently silent in release).
- L1: reconcile `deployment/grab-anything.service` with the inline systemd unit in `deploy.sh` (drift risk).
- L5: replace `unwrap()` in `db_service.rs` serialization with `.expect("...")` for clearer panic messages.

## Open Questions / Decisions Needed

1. **Is the deploy target still `grabanything.technicallyrural.com` on Linode `172.105.96.166`?** `deploy.sh` hard-codes both. Confirm before re-running.
2. **What happens to the existing deployed instance?** Does it have data we want to preserve, or is wiping `grocery_list.db` and starting fresh acceptable? Affects the bootstrap-migration plan.
3. **Are tokens long-lived?** Current capability tokens have no expiry. For public deploy, consider revocation UX (already implemented endpoint-side at `DELETE /api/lists/{id}/tokens`).
4. **`.github/workflows/deploy.yaml` only builds the frontend** — there is no automated server deploy yet. Pushing to master uploads a `frontend-dist.tar.gz` artifact but nothing consumes it. Manual `./deploy.sh` is still the deploy mechanism.

## Investigation Log

### 2026-05-06 — Initial audit
- Read CLAUDE.md, README.md, PLAN.md, AUDIT.md, deploy.sh, both CI workflows.
- Diffed all uncommitted changes; classified as Phase 6.2 + 6.3 implementation, complete with tests.
- `cargo test --workspace` → 138 pass.
- `cargo clippy` fails on 2 new `collapsible_match` errors in pre-existing `shared/src/lib.rs` code (rust 1.95.0). CI blocker.
- Frontend 6.4 is partial: HTTP token sending done, WS auth handshake NOT done, share-link UI absent.
- Identified critical coupling: deploying backend auth alone breaks WS sync because the new `ws_auth_phase` will close any client that doesn't send `WsMessage::Auth` within 5 s. Frontend 6.4 must ship at the same time (or sooner).

### Resume here
Suggested next steps in priority order:
1. Fix clippy lints (5 min). Commit.
2. Verify uncommitted Phase 6.2/6.3 commits cleanly (split into two: 6.2 first, 6.3 second). Push.
3. Implement frontend WS auth handshake in `ws_service.rs` (Phase 6.4 partial).
4. Add `/join/:token` route and Share button (Phase 6.5).
5. Strict CORS (Phase 6.6).
6. Plan a bootstrap migration for the existing deployed instance.
7. Run `./deploy.sh`, verify end-to-end.
