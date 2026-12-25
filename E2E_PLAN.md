# End-to-End Test Plan (Playwright)

> **Historical document.** Written before the e2e suite existed; everything below describes the tree as it was
> then and is kept for context only. It was **not** updated afterwards and contains claims
> that are now false (in particular about auth enforcement and CORS). For the current
> state see [AUDIT.md](./AUDIT.md) (re-verified 2026-09-12) and [CLAUDE.md](./CLAUDE.md).

Browser-based tests that validate the full stack: WASM frontend, IndexedDB persistence, WebSocket sync, and HTTP fallback. These cover scenarios that unit/integration tests cannot: real DOM interaction, SortableJS drag-and-drop, multi-tab sync, and true offline behavior.

## Setup

### Infrastructure

- **Location**: `e2e/` directory at repo root
- **Config**: `e2e/playwright.config.ts` targeting Firefox (primary), with optional Chromium run
- **Global setup**: `e2e/global-setup.ts` — starts backend (`cargo run -p backend`) and trunk (`trunk serve`) before any tests run
- **Global teardown**: kills both server processes
- **Base URL**: `http://localhost:8080`
- **Test fixtures**: custom fixture that provides a fresh list (with token) per test, using the HTTP API directly

### Test database isolation

Each test run needs a clean SQLite database. Options:
1. Pass `DATABASE_URL=sqlite:/tmp/e2e-test-<timestamp>.db` via env in global setup (preferred — no leftover state)
2. Expose a `DELETE /api/test/reset` endpoint gated behind a feature flag

Use option 1: create a temp DB path in global setup, export it in `process.env`, and delete the file in teardown.

### Auth tokens in tests

The bootstrap token endpoint (`POST /api/tokens/:list_id`) requires no auth for the first token on a list. Tests that need an authenticated list should call this endpoint directly via `request` fixture to obtain a token, then pass it to the frontend by seeding IndexedDB or navigating with the token in the URL once that flow exists.

---

## Test Suites

### 1. Dashboard (`e2e/tests/dashboard.spec.ts`)

| Test | Description |
|------|-------------|
| `renders existing lists` | Navigate to `/`, assert list names appear |
| `create list via form` | Type name, press Enter, assert new list card appears |
| `navigate to list` | Click a list card, assert URL changes to `/list/:id` |
| `delete list` | Delete a list, assert it disappears from dashboard |
| `list order persists on reload` | Reload page, assert lists appear in same order |

### 2. Item List View — CRUD (`e2e/tests/items.spec.ts`)

| Test | Description |
|------|-------------|
| `renders items for list` | Navigate to `/list/:id`, assert item titles visible |
| `create item via Enter` | Type in input, press Enter, item appears in list |
| `create multiple items` | Enter several items in sequence, all appear |
| `complete item via checkbox` | Click checkbox, item gets strikethrough / moves to completed |
| `uncomplete item` | Uncheck completed item, it returns to active |
| `item-details.spec.ts` | Click the summary to expand, edit summary and notes in place, Enter/Escape/click collapses |
| `Escape in the summary discards that edit` | Expand, type, press Escape, original title unchanged |
| `delete item` | Click delete button, item disappears |
| `empty state` | List with no items shows appropriate empty message |

### 3. Filters (`e2e/tests/filters.spec.ts`)

Set up a list with two active and two completed items via API before each test.

| Test | Description |
|------|-------------|
| `Active filter shows only incomplete` | Click Active, assert only incomplete items visible |
| `Completed filter shows only complete` | Click Completed, assert only completed items visible |
| `All filter shows everything` | Click All, assert all four items visible |
| `filter persists when completing item` | In Active view, complete an item — it disappears immediately |
| `filter persists when uncompleting item` | In Completed view, uncheck an item — it disappears |

### 4. Drag-and-Drop Reordering (`e2e/tests/reorder.spec.ts`)

SortableJS uses pointer events. Playwright's `dragAndDrop` works for pointer-event-based drag implementations.

| Test | Description |
|------|-------------|
| `reorder items in list` | Drag item 3 above item 1, assert new order persists after reload |
| `reorder item updates position in DB` | After drag, call `GET /api/items` (with token), verify `position` values reflect new order |

**Implementation note**: SortableJS fires `end` event after drop. Wait for the network request (`/api/sync` or WebSocket frame) to complete before asserting, to avoid flakiness.

### 5. Multi-Tab Real-Time Sync (`e2e/tests/sync-multitab.spec.ts`)

Uses Playwright's `browser.newPage()` to open a second tab in the same browser context (same origin, shared IndexedDB).

> **Important**: Tabs in the same context share IndexedDB but have separate WebSocket connections. This tests the WebSocket broadcast path.

| Test | Description |
|------|-------------|
| `item created in tab A appears in tab B` | Create item in tab A, assert it appears in tab B within 1s |
| `item completed in tab A reflects in tab B` | Check item in tab A, assert checkbox state syncs to tab B |
| `item deleted in tab A disappears from tab B` | Delete item in tab A, assert gone from tab B |
| `item title edit syncs across tabs` | Expand and edit in tab A, assert updated title in tab B |
| `list created in tab A appears in dashboard of tab B` | Create list in tab A, navigate tab B to `/`, assert new list visible |

**Implementation note**: Two pages in the same `browser.newContext()` share storage but Playwright does not support cross-context IndexedDB seeding. Open both pages from a fresh context; let the first page create the list and seed state, then open the second page to the same URL.

### 6. Offline Queue and Resync (`e2e/tests/offline.spec.ts`)

Uses Playwright's `context.setOffline(true)` / `context.setOffline(false)` to simulate network loss.

| Test | Description |
|------|-------------|
| `item created offline appears immediately in UI` | Go offline, create item, assert it appears without reload |
| `offline item syncs to server on reconnect` | Go offline, create item, go online, call `GET /api/items` with token, assert item present |
| `multiple offline mutations sync in order` | Go offline, create two items, go online, assert both appear server-side in creation order |
| `complete-then-delete offline syncs correctly` | Go offline, complete item, then delete it, go online, assert item is deleted server-side |
| `completing item offline then reloading shows it completed` | Go offline, complete item, reload page (IndexedDB), assert item shown as completed |
| `pending mutation indicator visible while offline` | Go offline, create item, assert some UI indicator of pending sync exists |

**Implementation note**: `context.setOffline(true)` cuts all network including WebSocket. After going back online, wait for the HTTP sync cycle (≤5s) or trigger it by observing the `POST /api/sync` request completing via `page.waitForResponse()`.

### 7. Page Reload Persistence (`e2e/tests/persistence.spec.ts`)

| Test | Description |
|------|-------------|
| `items persist across page reload` | Create items, reload, assert still present |
| `completed state persists` | Complete item, reload, assert still marked complete |
| `list order persists` | Create multiple lists, reload, assert same order |
| `item order persists after drag-reorder` | Drag to reorder, reload, assert new order maintained |

### 8. WebSocket Reconnection (`e2e/tests/ws-reconnect.spec.ts`)

This requires stopping and restarting the backend server process from the test. The global setup exposes the server process handle; tests that need to kill/restart the backend get it via a custom fixture.

| Test | Description |
|------|-------------|
| `UI stays functional when backend is down` | Kill backend, assert items still visible (from IndexedDB) |
| `mutations queue while backend is down` | Kill backend, create item in UI, restart backend, assert item syncs |
| `WebSocket reconnects after backend restart` | Kill backend, restart it, assert WS indicator (if visible) recovers; create item and verify it syncs |

**Implementation note**: Use `child_process.kill()` + `child_process.spawn()` in the fixture. After restart, wait for the backend health check (`GET /api/lists`) to return 200 before proceeding.

### 9. Token Auth Flow (`e2e/tests/auth.spec.ts`)

| Test | Description |
|------|-------------|
| `new list bootstraps a write token` | Create list via UI, use browser DevTools protocol to read IndexedDB `tokens` store, assert a token exists for that list |
| `read-only token cannot create items` | Obtain a read token via API, navigate to list page with that context, attempt to create item, assert rejected (either UI error or 403) |
| `wrong-list token cannot see other list's items` | Create two lists with separate tokens, navigate to list B with list A's token, assert list B items not shown |

**Implementation note**: Reading IndexedDB from Playwright requires `page.evaluate(() => /* IDB access */)`. Write a helper function that wraps this pattern.

---

## Priority Order

Implement in this order, as each group builds on the previous:

1. **Dashboard + CRUD** (suites 1–2): foundational, validates basic render and mutations
2. **Persistence** (suite 7): validates IndexedDB layer before adding offline complexity
3. **Filters** (suite 3): quick wins, pure UI logic
4. **Multi-tab sync** (suite 5): validates WebSocket broadcast, core differentiating feature
5. **Offline queue** (suite 6): validates the mutation queue and HTTP sync fallback
6. **Drag-and-drop** (suite 4): fragile, save for when core flows are stable
7. **WS reconnection** (suite 8): requires server process control, save for last
8. **Auth** (suite 9): blocked on frontend completing Phase 6.4

---

## Tricky Implementation Notes

### Waiting for WASM hydration

The Leptos WASM app takes a moment to mount. Add a global `waitForFunction` that checks for the presence of the root component's DOM node before each test:

```typescript
await page.waitForSelector('#app', { state: 'attached' });
```

Or configure a custom `beforeEach` in the base fixture.

### IndexedDB inspection

```typescript
async function readIndexedDB(page: Page, store: string, key: string) {
  return page.evaluate(({ store, key }) => {
    return new Promise((resolve, reject) => {
      const req = indexedDB.open('grab-anything', 5);
      req.onsuccess = () => {
        const tx = req.result.transaction(store, 'readonly');
        const getReq = tx.objectStore(store).get(key);
        getReq.onsuccess = () => resolve(getReq.result);
        getReq.onerror = () => reject(getReq.error);
      };
    });
  }, { store, key });
}
```

### SortableJS drag simulation

SortableJS listens for `pointerdown`/`pointermove`/`pointerup`. Playwright's `dragAndDrop` uses these events. If it proves unreliable, fall back to manually dispatching pointer events:

```typescript
await page.dispatchEvent(sourceSelector, 'pointerdown', { button: 0 });
await page.dispatchEvent(targetSelector, 'pointerup');
```

### Checking WebSocket frames (multi-tab tests)

Rather than inspecting WS frames directly, assert on the resulting DOM state with a generous timeout (e.g. `{ timeout: 2000 }`). This is more resilient than frame-level assertions.

---

## Files to Create

```
e2e/
├── playwright.config.ts
├── global-setup.ts
├── global-teardown.ts
├── fixtures/
│   ├── base.ts          # Custom test fixture with server handle + IDB helpers
│   └── api-helpers.ts   # Direct HTTP calls to seed/inspect state
└── tests/
    ├── dashboard.spec.ts
    ├── items.spec.ts
    ├── filters.spec.ts
    ├── reorder.spec.ts
    ├── sync-multitab.spec.ts
    ├── offline.spec.ts
    ├── persistence.spec.ts
    ├── ws-reconnect.spec.ts
    └── auth.spec.ts
```

Add to workspace `Cargo.toml`:

```toml
# No changes needed — e2e tests are JS/TS only
```

Add npm scripts to a root-level `package.json` (new file):

```json
{
  "scripts": {
    "test:e2e": "playwright test",
    "test:e2e:ui": "playwright test --ui"
  },
  "devDependencies": {
    "@playwright/test": "^1.50.0"
  }
}
```

---

## Open Questions

- **Auth Phase 6.4**: The frontend does not yet send tokens in WS auth or HTTP sync. Auth test suite (9) should be implemented only after Phase 6.4 ships.
- **CORS**: Currently always `Access-Control-Allow-Origin: *`. Multi-origin tests are not meaningful until Phase 6.6.
- **CI**: These tests require a full build (`trunk build` + `cargo build`). Cache the Rust/WASM artifacts aggressively; a cold build takes several minutes.
