# Security

For whoever runs a server or changes code that decides access: what is protected, how, and what
is not. Code locations are named so the claims can be checked. If the code and this document
disagree, one of them is a bug.

## The model

There are no accounts. A list is protected by *capability tokens*: random strings of at least
128 bits that each grant `read` or `write` on exactly one list. **Holding the token is the
access**, on any device, until it expires or is revoked. A share link is a URL with a token in it.

This means no sign-up and no identity data on the server. The price:

- **A write link makes its holder an equal owner.** They can edit, delete the list for everyone,
  create more links, and revoke anyone's access, including yours. The dashboard's one-click
  **Share** creates a write link. For someone who only needs to see the list, make a read link
  in the list's **Access** panel.
- **Access cannot be recovered.** If no device holds a write token for a list any more, nobody
  can get one.
- **A forwarded link works for whoever receives it.** The server cannot tell them apart.

## What the server knows

- All list names, item titles and notes, in plain text, with a history of changes that records
  device ids and times. There is **no end-to-end encryption**.
- A random id per browser, sent with each change.
- Only the SHA-256 hash of each token, so a stolen database does not contain usable tokens. It
  does contain every list.

## How access is enforced

- **HTTP.** `ExtractToken` (`crates/backend/src/capability.rs`) checks the token's hash,
  revocation, expiry and whether the list was deleted. Handlers call `require_write` before a
  change and compare the token's list with the target's.
- **WebSocket.** Nothing is sent or accepted before a valid `Auth`. After that the server forwards
  only changes to lists the client has a token for, and accepts changes only with a write token.
  `SocketGrants` (`handlers.rs`) checks the token again on every use, so revocation and expiry
  reach open connections.
- **Database.** `Database::apply_mutation` changes an item only if it really is in the list the
  request names. The checks above only cover the list a client *claims*.
- **New lists.** The list and its first token are stored together (`Database::register_list`),
  so knowing a list's id is never enough to claim it.
- **Limits.** Requests and open sockets are capped per client address, bodies and WebSocket
  messages by size, and silent sockets are closed (`rate_limit.rs`, `router.rs`, `state.rs`; the
  settings are in [.env.example](./.env.example)). `Mutation::validate` bounds names, titles and
  notes.
- **The app** hides editing on lists it may only read, and on those whose tokens were all refused
  as revoked or expired. That is convenience; the server enforces it.
- **Other websites** cannot act for a user: there is no cookie to abuse, and `CORS_ORIGINS` limits
  who may call the API from a browser.

The tests for these are `auth_integration_test.rs`, `ws_auth_test.rs`, `read_only_test.rs`,
`list_lifecycle_test.rs` and `hardening_test.rs` in `crates/backend/tests`.

## Where tokens are, and are not

- **In share links**, after the `#`. Browsers do not send that part to the server or to other
  sites. The join page removes it from the address bar and that history entry, and shows the
  list's name and the access level before accepting.
- **In the browser's storage**, readable by anyone who can use that browser profile and by any
  script running on the app's origin. There is no lock.
- **Not in request URLs**, so not in access logs. The backend logs only the path of a request.
- **In the backend log, in one case**: with `BOOTSTRAP_AUTH=off` and debug logging, the
  connecting client's tokens are written to it.

Links made by **Share** expire after seven days; the Access panel offers other lifetimes, or
none. The token a device creates with a list never expires. Expiry and revocation stop access to
the server; they do not remove the copy a device already has.

**A device keeps every link it accepts** and falls back to another when one stops working. To
remove someone, revoke every token they were given and, if one gave write access, every token they
may have made with it.

## Known weaknesses

- **Anyone can create lists.** `POST /api/lists` needs no token. It is limited per client address,
  so an attacker with many addresses can still fill the disk. Put a limiter in front of a public
  server.
- **A write token can store any amount of data.** Each request has a maximum size, but
  nothing caps what is stored in total, and messages on an open WebSocket are not rate limited.
  Deleting does not free everything: the server remembers each deleted id, even one that never
  existed, until the list is deleted.
- **IPv6 clients can avoid the per-address limits** by changing address.
- **Tokens are not rotated.** To replace one, create another and revoke the old one.
- **Token lookup is not constant-time.** It compares hashes of 128-bit random values, so timing
  gives an attacker nothing practical.
- **`BOOTSTRAP_AUTH=off` removes all protection.** It exists to rescue a server from before
  tokens. The backend warns at startup.

Out of scope: a compromised server, which sees everything; a compromised or shared device; user
accounts and end-to-end encryption, either of which would be a different design.

## Running it safely

1. Serve it only over HTTPS. Every request carries a token.
2. Set `CORS_ORIGINS` to the exact origin of the app.
3. Leave `BOOTSTRAP_AUTH` on. If a public server must run with it off, do so only until every
   list has a token.
4. Behind a reverse proxy set `TRUST_PROXY_HEADERS=on`, or all users share one rate limit. The
   proxy must replace the `X-Forwarded-For` that clients send, not add to it, or a client can
   evade the limits. Caddy does this unless `trusted_proxies` is set. Leave it off without a
   proxy.
5. Keep the backend's logs private. They contain list, item and device ids, and client addresses
   when a limit is hit. At debug level they also contain list contents.
6. Treat a share link like a password. If one leaks, revoke it in the list's **Access** panel;
   other people's access is not affected. If it was a write link, then check there for links its
   holder made before that, and revoke those too.

## Reporting a problem

The repository is public. For anything that should not be, contact the repository owner
directly; otherwise open an issue marked *security*.
