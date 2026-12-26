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

- Full plaintext of every list name, item title and notes, completion state and position, plus the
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
  `Authorization: Bearer <token>` (never the URL), verifies hash, revocation and expiry,
  and yields the token's `list_id` and permission. Every data handler takes it; writes also
  call `require_write`. `POST /api/sync` lets a read token pull, but rejects the whole
  request if a read token sends any mutation. It stops at the first mutation that targets a
  list other than the token's; earlier ones in the batch, for the token's own list, stay
  applied.
- WebSocket: after upgrade the client must send `Auth { tokens }` within 5 s. The server
  replies `AuthAck { subscribed_lists }`, forwards only those lists' broadcasts, and ignores
  inbound mutations unless the client presented a write token for their list. Tokens are
  verified again on every use (`SocketGrants`), so revocation and expiry also cut off
  sockets that are already open.
- Database: `apply_mutation` matches items on `id` **and** `list_id`, because the checks
  above only vouch for the `list_id` a mutation names, not for where its item really lives.
- Client: a list held with a read token is shown as "Read only", offers no edits, and
  `ItemStore` refuses to queue changes to it. The same goes for a list whose tokens have all
  been revoked or have expired. This is convenience, not enforcement.
- Tests: `tests/auth_integration_test.rs`, `tests/ws_auth_test.rs`, `tests/read_only_test.rs`,
  `e2e/tests/read-only.spec.ts`.

## Token lifecycle

| Property | Current state |
|----------|---------------|
| Scope | one list × {`read`, `write`} |
| Expiry | `expires_at` per token; a past value is rejected at mint time. The dashboard's one-click share link expires after 7 days; the Access panel offers 1 hour to 30 days or never. Bootstrap (device) tokens do not expire |
| Rotation | none |
| Revocation | Any holder of a **write** token can list the list's tokens (`GET /api/lists/{id}/tokens`, metadata only, with `is_current` marking their own) and revoke any of them by id (`DELETE /api/lists/{id}/tokens/{token_id}`); the "Access" panel in the list view does this. `DELETE /api/tokens/revoke` (bearer header) still revokes the token presented. Revoked holders get `TOKEN_REVOKED` and keep a read-only local copy, unless they hold another valid token for the list: a device keeps every link it accepts, so removing someone means revoking each token they were given. Deleting the list keeps its token rows (marked by the list tombstone) so holders receive `LIST_DELETED` rather than an indistinguishable 403. |
| Bootstrap | `POST /api/lists` creates the list together with its first write token, which the client generates and sends in the body. The server stores both in one transaction. A write token is required to mint more. |

## Threats and their status

| Threat | Consequence | Status |
|--------|-------------|--------|
| **Link leakage** — share URLs (`/join#<token>`) end up in chat logs, screenshots, shoulder-surfing | Anyone who sees the link has the list | Inherent to the model. Mitigations: TLS only; the token sits in the URL fragment, so it is never sent to the server (no access-log or proxy-log entry) and never sent as a referrer; the join page removes it from the address bar and history entry as soon as it loads; the join page shows what you are accepting before storing the token; any write-token holder can see every token on the list and revoke a leaked one from the Access panel; users should treat share links as passwords; share links expire (7 days by default, configurable per link in the Access panel). |
| **Tokens in URLs are logged** — the frontend used to send its sync token as `?token=`, and the request tracing span recorded the full URI | Raw write tokens appeared in backend logs at `info` | **Fixed (W1).** The frontend sends `Authorization: Bearer` everywhere; the span records the path only. Since 2026-11-14 the server reads tokens **only** from the `Authorization` header (`?token=` is ignored), and share links put the token in the fragment (`/join#<token>`), so no token is ever part of a request URL. Before that, opening a `/join/<token>` link wrote the token to Caddy's access log. |
| **Unauthenticated list creation without limits** — `POST /api/lists` is the bootstrap write | Disk-fill / spam by anyone who can reach the API | **Bounded (W1).** Per-client limit of 60/min on list creation and WebSocket upgrades (600/min on everything else), 16 KiB request bodies (64 KiB for `/api/items`, 2 MiB for `/api/sync`), 1,000-character names/titles, 10,000-character notes. Behind a proxy set `TRUST_PROXY_HEADERS=on` so the limit is per client, not per proxy. A distributed attacker can still create 60 lists per minute per IP; put a proxy-level limiter in front for public deployments. |
| **Bypass mode** — `BOOTSTRAP_AUTH=off` disables all token checks | Anyone who can reach the API can read and write everything | Explicit opt-in, warned at startup. Since W1 the mode works over HTTP as well as WebSocket, the shipped server setup turns it `on`, and the client bootstraps a token for every list it holds, so the mode should never be needed. |
| **Claiming someone else's list by its id** | Takeover of a list | **Fixed.** A list and its first token are created in one transaction, so there is never a list without a token to claim, and `POST /api/lists` for an existing id answers 409 unless the token already belongs to that list (AUDIT R1g). |
| **Cross-list access** with a valid token | Read/write another list | Prevented: every handler compares the target's `list_id` with the token's, and `apply_mutation` rejects a change to an item that is in a different list; WS filters both directions. Tested. |
| **Cross-origin abuse from a malicious site** | CSRF-style writes | Prevented by the CORS allowlist plus the fact that no cookie or ambient credential exists — the browser has to attach the token explicitly. |
| **Read token performing writes** | Data change by a read-only sharee | Prevented by `require_write` over HTTP and by `SocketGrants::can_write` over the WebSocket (AUDIT R1j). |
| **Revoked token on an open WebSocket** | A removed sharee keeps reading and writing until they disconnect | Prevented: tokens are verified on every use, and the socket closes at the list's next change (AUDIT R1l). |
| **Timing attack on token lookup** | Token recovery | Lookup is by hash equality in SQLite; the hash is not secret-dependent in a way that leaks the token. Not a practical concern at 128 bits of entropy. |
| **Denial of service over WebSocket** | Memory/CPU exhaustion | **Bounded:** 256 KiB message/frame cap, upgrades rate-limited per client, 50 open connections per client (`WS_MAX_CONNECTIONS_PER_CLIENT`; an IPv6 client can get round it by changing address), and connections that answer no ping for 90 s are closed. |
| **Malformed data** — unbounded strings, non-finite positions | Storage bloat; `NaN` would break position sorting | **Fixed (W1).** Validated on every write path server-side; sanitised client-side. |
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
   Set `TRUST_PROXY_HEADERS=on` when a reverse proxy sets `X-Forwarded-For`, otherwise
   every client shares one rate-limit bucket.
3. Treat share links as passwords. Prefer `read` tokens for people who only need to see the list.
4. If a share link leaks, open the list's Access panel and revoke that token; the other
   holders are unaffected.
5. Keep backend logs private anyway; they no longer contain tokens, but they do contain list ids and request ids.

## Reporting

Open an issue marked *security*, or contact the repository owner directly for anything
that should not be public.
