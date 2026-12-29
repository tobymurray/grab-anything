# CLAUDE.md

Guidance for anyone, human or AI, changing this repository. It covers what the code does not make
obvious. **If this file disagrees with the code, the code is right: fix the file.**

Setup and running locally: [README.md](./README.md). Wire protocol: [API.md](./API.md). Threat
model: [SECURITY.md](./SECURITY.md). Known limits and ideas: [PLAN.md](./PLAN.md). Server
operation: [deployment/README.md](./deployment/README.md). Backend settings:
[.env.example](./.env.example). Put a fact in the one that owns it and link to it elsewhere.

## Commands

CI runs these; run them before pushing.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo check -p frontend --all-targets --target wasm32-unknown-unknown   # the only check of #[wasm_bindgen_test] code

cargo build -p backend          # the browser tests run target/debug/backend as it is
cd e2e && npm ci && npx playwright install
npx playwright test             # add --project=firefox, webkit or chromium for one browser
```

`cargo test` includes a simulation: random edits, delays, lost answers and reloads on several
devices, against the real backend. After a change to syncing, run more of it than CI does:

```bash
SYNC_SIM_CASES=5000 SYNC_SIM_SEED=7 cargo test -p sync-core --test simulation   # a seed fixes the cases
```

A push to `master` also deploys, once CI passes.

## Where things live

| Path | Holds |
|------|-------|
| `crates/shared/src/lib.rs` | `Mutation` and how it applies, conflict and validation rules, wire types, `PROTOCOL_VERSION` |
| `crates/shared/src/fractional.rs` | Order keys for positions |
| `crates/backend/src/router.rs` | Routes and size limits. `build_router` is what the tests run; CORS and request logging are added in `main.rs` |
| `crates/backend/src/capability.rs` | Tokens: who may do what |
| `crates/backend/src/handlers.rs` | HTTP handlers and the WebSocket |
| `crates/backend/src/db.rs` | SQLite: schema, `apply_mutation`, snapshots, compaction |
| `crates/sync-core/src/` | `SyncCore`: a device's lists, items, queue and cursors, and what each event does to them. No browser, no I/O |
| `crates/sync-core/tests/simulation/` | Random devices against the real backend; `found.rs` holds the cases it found |
| `crates/frontend/src/store.rs` | `ItemStore`: runs `SyncCore` in the browser, and holds what is not syncing: tokens, refused changes, undo, when to sync |
| `crates/frontend/src/list_tokens.rs` | The tokens a device holds for a list, and which one it uses |
| `crates/frontend/src/{db,sync,ws}_service.rs` | IndexedDB, HTTP and the WebSocket |
| `crates/frontend/src/components/` | The UI |
| `crates/frontend/public/service-worker.js` | Offline copy of the app |
| `crates/backend/tests/`, `e2e/tests/` | Backend and browser tests |

## How an edit travels

`SyncCore` decides and `ItemStore` acts: an event goes in (an edit, a WebSocket message, an answer
to a sync request), and the `Effects` that come back say what to save, send or fetch.
`ItemStore::perform` carries them out.

1. `ItemStore::apply_unified_mutation` hands the mutation to `SyncCore::edit`, which applies and
   queues it. The changed rows and the queue go to IndexedDB in one transaction. Nothing waits for
   the network.
2. If the WebSocket is subscribed to the list, the mutation is also sent there at once.
3. The server logs it under the list's next sequence number, applies it, and broadcasts it to all
   subscribers, the sender included. That echo takes it out of the queue.
4. A periodic round sends whatever is still queued with `POST /api/sync`, one request per list, each
   with that list's best token and its cursor. A full round, which also fetches other people's
   changes, runs at startup, on coming online, once the server has acknowledged a WebSocket, on a
   gap in the sequence numbers, and now and then while the WebSocket is down.

A new list has no token until `ItemStore::ensure_token` registers it, which happens before its
first sync.

## Rules that must hold

- **A mutation sets a value; it never depends on the current one.** `ItemField::Completed(true)`,
  not a toggle. It may be applied any number of times.
- **One conflict rule in every place**: strictly newer wins, ties keep what is there. The
  client's side is `Item::set` for items, and `Mutation::apply_to_lists` with `merge_lists_lww` for
  lists; the server's is the SQL of `Database::apply_mutation`. Change both sides, or devices drift
  apart.
- **Deleting an item is final.** The server skips every later change to it (`deleted_items`), and
  clients ignore late messages that still carry it (`SyncCore::deleted`).
- **Stamp edits with `ItemStore::stamp`**, never the bare clock. Otherwise a device with a slow
  clock loses against values it has already seen.
- **Sync rules belong in `SyncCore`**, where the simulation tests them. `ItemStore` must not change
  lists, items, queue or cursors any other way.
- **A cursor is stored only after the rows it covers.** Otherwise a reload in between skips those
  changes for good. That is why `db_service.rs` updates `localStorage` only once it has seen the
  transaction committed.
- **All local changes go through `apply_unified_mutation`**, so that they are validated, saved and
  queued, and refused on read-only lists.
- **Every handler checks the token and its list**, over HTTP and WebSocket. The list id in a
  mutation is only the client's claim, so SQL that changes an item matches `id` and `list_id`.
- **Tokens never go in a request URL or a log.** Only their hash is stored.
- **Bump `PROTOCOL_VERSION` on any change to the messages.** The app is served from a cache, so
  this is how an open tab learns that it is outdated.
- **Existing SQLite data must survive an upgrade.** Put changes in `Database::migrate`, which runs
  at every start and must be safe to repeat. The one exception is
  [a database from before protocol version 3](./deployment/README.md#a-database-from-before-protocol-version-3).
- **A `Mutation` is also a storage format**: devices keep unsent ones and the server's log keeps
  old ones. After a change to its shape, stored ones must still be readable.
- **Every action works by touch, keyboard and screen reader.** Dragging has reorder mode as its
  alternative; both use `ItemStore::move_row`.

### Adding a field or a `Mutation` variant

The compiler finds most places, but not these:

- **A field**: its column in `Database::migrate`, for an item with a `<column>_updated_at` next to
  it; a default in `StoredItem`; and a name of its own in `mutation_type`, or `equals_for_dedup`
  drops one of two different edits.
- **A variant**: the `_ =>` arms of `apply_to_lists` and `apply_to_items`, and `changes_a_list` in
  `Database::apply_mutation_tx`. If it carries an `updated_at`, `Mutation::updated_at` must return
  it, because compaction goes by that.
- `PROTOCOL_VERSION`, for both.

## Things that surprise

**Browser storage**

- Tabs share IndexedDB and `localStorage`, but each knows only its own edits. Write one record or
  a change (`Save`, `QueueChange`, `TokenChange`), never a whole collection from memory.
- **Raising `DB_VERSION` deletes everything the browser stored: lists, items, unsent edits, tokens
  and `localStorage`.** Without its tokens the device cannot open its lists again. Adding a field
  does not need it: give the field a default in `StoredItem`.
- The queue is also written to `localStorage`, because a reload can overtake an IndexedDB write. A
  new list's token is kept there too until it is seen in IndexedDB.
- Nothing syncs until IndexedDB has been read (`SyncCore::is_restored`). A list whose token is not
  loaded yet would be registered again.

**Tokens on a device**

- A list with no entry in `ItemStore::tokens` counts as made here: it can be edited, and will be
  registered. That is why refused tokens are kept, marked `rejected`.
- `TOKEN_UNKNOWN` alone does not count as a refusal, because the server may be running with the
  wrong database. It does once the server recognises another of the list's tokens.
- The server decides whether a token has expired; the device's clock may be wrong.

**Items**

- Undo delays the `ItemDelete`; it cannot add the item again, because deletion is final.
- Read items with `ItemStore::items()`. The `items` field includes one whose deletion can still be
  undone.
- An expanded item stays visible whatever the filter says, so that a change from another device
  never removes an editor in use. Unsaved text is saved on blur, collapse, leaving the view and
  hiding the page.
- `ItemStore::move_row` needs exactly the rows on screen, in order. Any other slice puts the item in
  the wrong place.
- Two items can have [the same position](./API.md#mutations). No key fits between them, so a move
  there changes other items' positions too (`calculate_reorder_positions`).
- **While a row is held, the list on screen does not change.** SortableJS takes rows that shift under
  the pointer for a move, and puts back a row that was removed. Changes that arrive meanwhile are
  shown once it is let go (`holding`).
- **Never move a row that has the focus in the DOM**: the browser drops the focus, and with it
  whatever is typed next. Leptos's keyed `<For>` would, so its `rows` keep their old order
  (`keep_rows_in_place`), and `arrange_rows` moves the other rows around the focused one. Focusing
  again afterwards is not enough: it saves the draft in Chromium and breaks an IME composition.

**Server**

- The newest log entry of an update is not always the winner: a late, older edit is logged too.
  Compaction keeps the one with the latest `updated_at`.
- Sequence numbers have gaps after compaction but are never reused, so `LIST_HEAD` counts
  `compaction_floor` as well. Restoring a backup relies on this
  ([deployment/restore-backup.sh](./deployment/restore-backup.sh)).
- A transaction that reads before it writes needs `BEGIN IMMEDIATE`. Otherwise SQLite fails it at
  once, instead of waiting, when another one is writing.
- Tokens outlive their list, so that a device that was away is told "deleted", not "refused".

**Service worker**

- It answers from its cache first, in development too. If `trunk serve` shows an old build,
  unregister it in the browser's developer tools.
- CI replaces `VERSION` in it on every build, so a release needs no manual change. A file the page
  does not reference from `index.html` must be added to `STATIC_ASSETS` to work offline.

**Building and testing**

- `log_debug!` disappears in release builds, so a variable used only there needs a leading `_`.
- The browser tests **kill whatever listens on their two ports**. When another checkout may be
  running them, set `E2E_BACKEND_PORT` and `E2E_FRONTEND_PORT`.
- Drag and drop comes from a vendored SortableJS:
  [how to upgrade it](./crates/frontend/public/vendor/README.md).
