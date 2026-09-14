# W2 — Sync correctness and scale: plan and recommendation

Status: **approved and implemented on 2026-09-13**, with one deliberate change from the
plan below: because the owner guaranteed there are no users, the cursor went into the
wire format directly (server per-list sequence numbers in `SyncRequest.since`,
`SyncResponse.cursor` and `WsMessage::Mutated.seq`) instead of being bolted on, Defect B
took the "proper" fix (B2, string order keys) instead of B1, and the IndexedDB schema was
bumped to v6. The Matrix-style cursor model that motivated this is described in the
discussion that approved it; the mechanics are documented in CLAUDE.md ("Sync Strategy",
"Position-Based Ordering") and API.md. Items §3.1 (server-side LWW guard) and §3.2 (monotonic
`updated_at`) were implemented after their own approvals; §3.3 (a randomised
multi-device convergence test) remains open.
The original plan follows unchanged, dated 2026-09-12.

This covers the three items in the modernisation brief's W2: the unbounded mutation log
(Defect A), `f64` position exhaustion (Defect B), and the LWW-vs-CRDT fork. Each section
ends with a concrete recommendation and what approval it needs under the brief's
stop-and-ask rules (Mutation shape, IndexedDB schema, conflict-resolution semantics).

## 0. Measured baseline

| Artifact | Measured 2026-09-12 |
|----------|---------------------|
| release `.wasm` (after `wasm-opt -Oz`) | 722,379 B |
| same, `gzip -9` | 284,923 B |
| JS glue | 69,823 B |

The brief's premise that "this bundle is already multi-megabyte" is **wrong**: that was
the unoptimised `trunk serve` build (16.6 MB). Everything below is costed against 722 KB.

## 1. Defect A — the mutation log grows without bound

### What happens today

- Every applied mutation is appended to `mutations` (`db.rs::apply_mutation`, also the
  REST handlers). Nothing deletes from it.
- `/api/sync` returns every row for the token's list with `timestamp > last_sync_timestamp`.
- The frontend keeps `last_sync` **in memory only** (per list, since the W1 refactor). Every
  page load starts at `None`, so **every reload replays the list's entire history**, and a
  brand-new device does the same. Cost is O(lifetime), not O(changes since last seen).
- `POST /api/lists` (the bootstrap create) does not log a `ListAdd`, so history replay
  alone cannot reconstruct a list anyway; the client already needs a state fetch.

### Design

Two changes, independently shippable, no `Mutation` shape change:

**A1. Snapshot-first bootstrap (client + one endpoint).**
Add `GET /api/lists/{id}/snapshot` → `{ list, items, timestamp }` where `timestamp` is
the server clock at read time (read inside one SQLite transaction with the state so it
is a consistent cut). The client, on first contact with a list (no stored `last_sync`),
loads the snapshot, merges LWW, and stores `last_sync[list] = timestamp`. From then on
`/api/sync` only pulls deltas. This alone makes a fresh client O(state).
The client already fetches lists + items per token at startup (W1); this replaces those
two calls with one and, crucially, gives the client a **server** timestamp to resume from
(a client-clock timestamp would be wrong under skew).

**A2. Persist `last_sync` per list and prune the log by retention.**
- Persist `last_sync` in `localStorage` under one key (`last_sync:v1` → JSON map). This
  avoids an IndexedDB schema bump. (If the team prefers IndexedDB, it is a v6 upgrade
  adding a `sync_state` store — allowed but needs the approval the brief requires.)
- Server: a periodic task (hourly) deletes `mutations` rows with
  `timestamp < now - RETENTION` where `RETENTION` defaults to 30 days
  (`MUTATION_RETENTION_DAYS`, 0 = never prune). Also collapse same-target update rows
  older than 24 h: keep only the newest `ItemUpdateTitle` / `ItemSetComplete` /
  `ItemUpdatePosition` per item, and the newest `ListUpdate*` per list — those are
  idempotent absolute-state writes, so the newest one is a complete summary of the rest.
- Server: `/api/sync` compares `last_sync_timestamp` with the oldest retained row for the
  list. If the client is older than the retention floor, respond
  `{ "mutations": [], "timestamp": …, "snapshot_required": true }` (additive field; old
  clients ignore it). The client then does A1 again. This is the same recovery shape as
  the existing `ResyncRequired` WebSocket message.

Result: sync cost bounded by change volume within the retention window; a client offline
longer than the window falls back to a state snapshot. Storage bounded by 30 days of
changes plus current state.

### Tests
- Backend: pruning deletes only rows past the floor; collapse keeps the newest per target
  and never touches `ItemAdd`/`ListAdd`/deletes; `snapshot_required` set exactly when
  `last_sync < floor`; snapshot endpoint is token-scoped (403 for another list).
- Frontend: `last_sync` round-trips through `localStorage`; a `snapshot_required`
  response triggers a snapshot fetch and does not move pending mutations to failed.
- e2e: reload does not re-download history (assert on the sync request body's
  `last_sync_timestamp` being non-null on the second load).

### Approval needed
None for the wire format (all additive). **Ask** only if you prefer the IndexedDB v6
route for `last_sync` over `localStorage`.

## 2. Defect B — `position: f64` exhausts

### What happens today

`calculate_reorder_position` uses the midpoint of the two neighbours. Each insertion
between the same pair halves the gap. Positions are small integers initially, so the gap
reaches the `f64` ulp after roughly 50 halvings; after that the midpoint equals a
neighbour and two items tie. `partial_cmp().unwrap()` does not panic on ties, but order
becomes arbitrary and every subsequent insert at that spot also ties. Realistic trigger:
repeatedly dragging new items to the second slot of a long-lived list.

### Options

| Option | Wire/storage change | Converges under concurrent moves | Cost |
|--------|--------------------|----------------------------------|------|
| **B1. Keep `f64`, renormalise when a gap gets thin** | none | same as today (per-item LWW on position) | ~60 lines shared + tests |
| B2. String fractional index (LexoRank / `fractional-indexing`) | `position: f64 → String` on `Item`, `List`, three `Mutation` variants; IndexedDB records; SQLite columns | same as today; keys never exhaust | Mutation shape change = migration of in-flight pending mutations on every device; SQLite column migration; f64→string ordering comparator everywhere; ~1 KB extra wasm for a dependency or ~150 lines hand-rolled |
| B3. Loro movable list | replaces positions entirely | yes (real move semantics) | +1.37 MB wasm; see §3 |

### Recommendation: B1

- In `shared`: `calculate_reorder_position` returns an enum `Reposition::Single(id, pos)`
  or `Reposition::Renormalise(Vec<(id, pos)>)`. It picks `Renormalise` when the gap it
  is about to create is below `MIN_GAP = 1e-6` (≈ 20 consecutive inserts at one spot from
  integer spacing; far from the ulp so `f64` stays exact). Renormalise assigns
  `1.0, 2.0, …` in the intended final order.
- The store emits one `ItemUpdatePosition` per affected item, all with the same
  `updated_at`. Every emitted mutation is still idempotent and absolute-state.
- Convergence argument: two devices that renormalise concurrently from the **same** state
  compute the **same** assignment (sort is deterministic on `(position, id)`), so LWW picks
  identical values. If they renormalise from divergent states, per-item LWW can interleave
  the two assignments — the same class of anomaly LWW already has for a single concurrent
  move, not a new one. It is rare (needs two devices reordering the same thin gap within
  the same offline window) and self-heals on the next reorder.
- Also fix `next_item_position`/list positions to use the same helper, and reject
  non-finite positions (done in W1).
- Tests: property test (`proptest`, dev-dependency in `shared` only, zero wasm cost) that
  any sequence of `insert-at-index` operations keeps items strictly ordered and never
  produces two equal positions; unit test that 100 inserts at index 1 trigger exactly the
  expected renormalisations and end strictly ordered.

B2 is the "proper" fix and is what I would choose for a fresh schema. Here it costs a
`Mutation` shape change, which the brief classes as a migration of every device's
IndexedDB queue, plus a SQLite migration, for a problem B1 removes in practice. Revisit
only if B1's renormalisation shows up in the field.

### Approval needed
None for B1 (no shape change, no semantic change to LWW). **Ask** before B2.

## 3. The fork — LWW vs. CRDT

### Measured cost (probe crates in the session scratch dir, same release profile as the app)

| Library | Δ `.wasm` raw | Δ gzip | vs. today's 722 KB / 285 KB |
|---------|--------------:|-------:|-----------------------------|
| `yrs` 0.27.4 (Yjs port) | +206,438 B | +85,930 B | +29 % / +30 % |
| `automerge` 0.11.0 | +736,411 B | +287,663 B | +102 % / +101 % |
| `loro` 1.16.0 | +1,368,792 B | +534,722 B | +189 % / +188 % |
| stay with LWW | 0 | 0 | — |

Each probe creates a document, writes a map with text/bool/f64 fields, merges an update
from a second document, and was executed under Node to confirm the merge path is live.
Real-app deltas would be somewhat smaller (shared `serde`, `getrandom`, `js-sys` dedupe
under LTO) but the ranking cannot change: the bulk is the CRDT engines themselves.

### What a CRDT would actually buy this schema

The data model is five scalar fields (`name`, `title`, `completed`, `position`,
`is_default`) plus ordering. For scalar registers every one of these libraries **is** an
LWW register — they merely replace wall-clock `updated_at` with a Lamport counter plus
peer id for tie-breaking. Two devices renaming the same item offline still lose one rename
under all three. The only semantic gap a CRDT closes here is **concurrent move
correctness**, and only Loro has a movable list (`yrs` 0.27.4 has no move op; Automerge
0.11.0 has a published algorithm but nothing shipped). None of the app's fields is
collaborative text, so the rich-text engines — the largest part of each library — are
dead weight.

### Recommendation: stay with LWW, make it provable

1. **Server-side LWW guard (fixes AUDIT R5).** `db.rs::apply_mutation` applies
   `ItemUpdate*` / `ListUpdate*` unconditionally, so a device that reconnects late can
   overwrite a newer value and every fresh client then reads stale state. Change the
   `UPDATE … WHERE id = ?` to `WHERE id = ? AND updated_at < ?` (strictly older wins
   nothing; ties keep the existing row, matching the client's `*_mutation_wins_lww`).
   The mutation is still logged so peers with older state converge. This makes the
   server apply exactly the client's rule. **This is a change to conflict-resolution
   semantics (server side) and needs your approval**, though it only makes the server
   consistent with what the client already does.
2. **Logical timestamp hardening without a shape change.** Keep `updated_at` in
   milliseconds but make the client never emit a value ≤ the entity's current
   `updated_at`: `updated_at = max(now, current + 1)`. This is a hybrid-logical-clock
   in the cheapest form and removes the "device 5 minutes behind always loses" anomaly
   for edits that happen after the device has seen the newer value. No wire change.
3. **Convergence tests you can point at.** In `shared`, a `proptest` harness that
   generates N devices, a random interleaving of create/rename/complete/move/delete
   operations with random offline partitions, delivers mutations in arbitrary order with
   duplicates, and asserts every device ends with identical `(id, title, completed,
   order)` state. This is the "convergence you can prove" bar in the brief's §2, for the
   semantics we actually have. It would have caught R5.
4. Re-evaluate Loro if and only if a real requirement for concurrent-move correctness or
   collaborative text appears; budget +1.4 MB raw / +0.5 GB gzip is the price, and the
   migration would replace `position` and the `Mutation` enum wholesale.

### Approval needed
Item 1 (server LWW guard) — yes, explicitly. Items 2–3 — no shape or semantic change;
I will proceed with them unless told otherwise.

## 4. Suggested order and effort

| Step | Depends on | Approval | Size |
|------|-----------|----------|------|
| B1 renormalisation + proptest ordering | — | no | small |
| §3.2 monotonic `updated_at` | — | no | tiny |
| §3.3 convergence proptest | — | no | medium |
| A1 snapshot endpoint + client resume from server timestamp | — | no | small |
| A2 persist `last_sync` (localStorage) + retention pruning + `snapshot_required` | A1 | only if IndexedDB route preferred | medium |
| §3.1 server LWW guard | §3.3 (to prove it) | **yes** | tiny |
| B2 string positions | — | **yes** | large; not recommended now |
| CRDT migration | — | **yes** | very large; not recommended |
