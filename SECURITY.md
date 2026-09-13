# Security model and threat model

Last verified against the code: **2026-09-12**. Open items reference the risk IDs in
[AUDIT.md](./AUDIT.md).

## The model in one paragraph

grab-anything is a **capability-URL system**. There are no accounts, logins, or sessions.
A *capability token* is 128 random bits (base64url) that grants `read` or `write` access
to **exactly one list**. Possession of the token *is* the authorization: anyone who has the
string has the access, from any device, forever, unless the token is revoked or has an
expiry. Sharing a list means handing someone a URL that contains a token. This is the
intended model. It trades the recovery and audit story of user accounts for zero
onboarding friction and no identity data on the server.

## What the server holds and can see

- Full plaintext of every list name, item title, completion state and position, plus the
  complete mutation history with device ids and timestamps. **There is no end-to-end
  encryption**; adding it would change what the server can do (no server-side sync
  validation, no FK checks) and is explicitly out of scope without a design decision.
- Only the **SHA-256 hash** of each token. A database leak does not directly leak usable
  tokens.
- A stable per-browser `device_id` (random, stored in `localStorage`) on every mutation.

## Trust boundaries

| Boundary | Protection | Notes |
|----------|------------|-------|
| Browser ↔ server | TLS terminated by Caddy in the reference deployment | The app must never be served over plain HTTP in production: every request carries a bearer-equivalent secret. |
| Browser storage | IndexedDB `tokens` store, same-origin | Anyone with access to the unlocked device has the tokens. There is no local lock. |
| Server process | Token verified per request/handshake; CORS allowlist | `BOOTSTRAP_AUTH=off` disables all checks — see below. |
| Server logs | — | See "tokens in URLs". |

## How authorization is enforced

- HTTP: the `ExtractToken` extractor (`crates/backend/src/capability.rs`) reads
  `Authorization: Bearer <token>` or `?token=<token>`, verifies hash, revocation and expiry,
  and yields the token's `list_id` and permission. Every data handler takes it; writes also
  call `require_write`. `POST /api/sync` rejects the whole batch if any mutation targets a
  list other than the token's.
- WebSocket: after upgrade the client must send `Auth { tokens }` within 5 s. The server
  replies `AuthAck { subscribed_lists }`, forwards only those lists' broadcasts, and ignores
  inbound mutations for other lists.
- Tests: `tests/auth_integration_test.rs`, `tests/ws_auth_test.rs`.

## Token lifecycle

| Property | Current state |
|----------|---------------|
| Scope | one list × {`read`, `write`} |
| Expiry | supported server-side (`expires_at`), but the frontend always mints with `null`, so tokens never expire in practice |
| Rotation | none |
| Revocation | `DELETE /api/tokens/revoke?token=` revokes **the token presented**. There is no listing of a list's tokens and no way to revoke a token you do not hold. A leaked share token you no longer have cannot be revoked except by deleting the list. (AUDIT R1f) |
| Bootstrap | `POST /api/lists` (no token) creates the list; `POST /api/lists/{id}/tokens` mints the first token with no auth **only while the list has zero tokens**. After that a write token is required to mint more. |

## Threats and their status

| Threat | Consequence | Status |
|--------|-------------|--------|
| **Link leakage** — share URLs (`/join/<token>`) end up in browser history, chat logs, referrer headers, screenshots, shoulder-surfing | Anyone who sees the link has the list | Inherent to the model. Mitigations: TLS only; the join page shows what you are accepting before storing the token; users should treat share links as passwords. Better mitigation would be expiring share links (server supports `expires_at`; frontend does not use it). |
| **Tokens in URLs are logged** — the frontend sends its sync token as `?token=`, and the request tracing span records the full URI | Raw write tokens appear in backend logs at `info` | **Open — AUDIT R1e.** Fix: send the token in the `Authorization` header and redact the query string from the span. |
| **Unauthenticated list creation without limits** — `POST /api/lists` is the bootstrap write, and there is no rate limit and no size cap beyond Axum's 2 MiB default body limit | Disk-fill / spam by anyone who can reach the API | **Open — AUDIT R1a.** Fix: per-IP rate limiting on the unauthenticated routes, a small body limit on `/api/*`, and length caps on `name` / `title`. |
| **Bypass mode** — `BOOTSTRAP_AUTH=off` disables all token checks | Anyone who can reach the API can read and write everything over the WebSocket | Explicit opt-in, warned at startup. Note that the HTTP sync path is *broken* in this mode rather than open (AUDIT R1b), and `deploy.sh` currently writes `off` on a fresh deploy. The recommended target state is that this mode is never needed: the client bootstraps every list it holds. |
| **Bootstrap claim window** — a list with zero tokens can be claimed by anyone who knows its UUID | Takeover of a list whose creator's token mint failed | Ids are UUIDv7 with 74 random bits, so guessing is infeasible; the exposure is lists whose ids leaked (e.g. from a `/list/<id>` URL) *and* which never got a token. **Open — AUDIT R1g.** |
| **Cross-list access** with a valid token | Read/write another list | Prevented: every handler compares the target's `list_id` with the token's; WS filters both directions. Tested. |
| **Cross-origin abuse from a malicious site** | CSRF-style writes | Prevented by the CORS allowlist plus the fact that no cookie or ambient credential exists — the browser has to attach the token explicitly. |
| **Read token performing writes** | Data change by a read-only sharee | Prevented by `require_write`. Note that `POST /api/sync` requires `write`, so a read-only sharee cannot use HTTP sync at all; they only receive via WebSocket. |
| **Timing attack on token lookup** | Token recovery | Lookup is by hash equality in SQLite; the hash is not secret-dependent in a way that leaks the token. Not a practical concern at 128 bits of entropy. |
| **Denial of service over WebSocket** — unlimited connections, default 64 MiB message cap, no idle timeout | Memory/CPU exhaustion | **Open — AUDIT R1h.** |
| **Malformed data** — unbounded strings, `NaN`/`inf` positions | Storage bloat; `NaN` breaks position sorting (`partial_cmp().unwrap()`) | **Open — AUDIT R1i.** |
| **Server-side stale overwrite** — an old update arriving late is applied unconditionally | Data regression for fresh clients | Not a security issue but a trust issue; AUDIT R5. |

## Out of scope (by decision, not by omission)

- **User accounts / identity.** Replacing capability tokens with accounts would be a
  different product. Not planned.
- **End-to-end encryption.** Changes the server's role fundamentally. Requires an explicit
  design decision before any work.
- **Protecting against a compromised server.** The server sees everything.
- **Protecting against a compromised or shared device.** Tokens are readable by anyone
  using the browser profile.

## Operating it safely

1. Serve only over HTTPS. Set `CORS_ORIGINS` to the exact origin.
2. Leave `BOOTSTRAP_AUTH` unset (defaults to on). Do not run with `off` on the public
   internet; if you must, only until every list has a token, then flip it back.
3. Treat share links as passwords. Prefer `read` tokens for people who only need to see the list.
4. Rotate a compromised list by creating a new list and deleting the old one until
   list-wide token management exists.
5. Keep backend logs private; until AUDIT R1e is fixed they contain tokens.

## Reporting

Open an issue marked *security*, or contact the repository owner directly for anything
that should not be public.
