# Known limits and ideas

For deciding what to work on next. Security limits are in [SECURITY.md](./SECURITY.md). Remove an
entry when it is done; git keeps the history.

## Known limits

### Sync

- **Two devices editing the same field at once keep only the later edit.** This matters most for
  notes. An item's title, completion, notes and position are resolved separately; a list's name
  and position are not.
- **"Later" depends on device clocks.** A device always stamps an edit after anything it has
  seen, so a slow clock only loses to edits it had not received yet.
- **Nothing shows that the server does not recognise a list's token.** The list stays editable and
  its edits stay queued, in case the server is running with the wrong database. If the token is
  gone for good, they never sync.
- **An edit can be lost to some devices if it reached the server both before and after its item was
  added.** `Database::compact` keeps the first of the two log entries, and a device that reads the
  log has no item yet to apply it to.
- **One refused change fails all the changes sent with it.** They leave the queue together. The
  banner offers a retry, but only until the page is reloaded; after that nothing shows that they
  never synced.
- **Local save errors are silent.** `db_service.rs` ignores failed writes, for example when
  storage is full, and stops working if the database cannot be opened.

### Operation

- **Backups stay on the server.** They do not survive losing it. See
  [deployment/README.md](./deployment/README.md#backups).
- **No metrics, and `/health` does not check the database.**
- **Schema changes are hand-written** in `Database::migrate`, with no version number and no way
  back except the backup taken before each deploy.

### Test coverage

- The CORS allowlist has no test. It is set up in `main.rs`, outside the router the tests use.
- The `#[wasm_bindgen_test]` tests are compiled in CI but never run.
- The random tests of syncing (`crates/sync-core/tests/simulation`) replace the browser and
  `ItemStore` with a model, and do not move lists. What they leave out is marked `EXCLUDED`.
- The accessibility checks do not cover the join page or the Access panel's list of tokens.
- Playwright's WebKit is not Safari on a real iPhone.

## Why there is no CRDT

An item is a few independent values. For those, the CRDT libraries also keep only the last write,
so they would not save the losing edit. What one could add is better merging of concurrent moves,
or of text inside notes. Those tried added from about 0.2 MB (`yrs`, which has no move operation)
to 1.4 MB (`loro`, which has one) to a `.wasm` of under 1 MB. Reconsider if merging text inside
notes becomes a real need.

## Ideas

- **Items**: due dates, steps within an item, importance, recurring items, reminders.
- **Lists**: smart lists such as "Today" and "Important", groups, colours.
- **Finding and ordering**: search across lists; sort by name, date or importance.
- **Interface**: undo for deleting a list, swipe to complete, keyboard shortcuts, the offline
  banner on the dashboard too, a sign that everything is synced.
- **Download size**: see what fills the `.wasm` with `twiggy top`, and load rarely used parts
  later.
