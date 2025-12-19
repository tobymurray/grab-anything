# Sync Correctness Fix Plan

## Status: Step 1 Complete ✅

**Completed:** Error Detection and Classification
**Date:** 2025-12-19

---

## Step 1: Error Detection and Classification ✅ COMPLETE

### What Was Implemented

Added comprehensive error classification to distinguish between retriable and non-retriable sync failures.

**Changes:**
- Created `SyncError` enum with 5 error types (sync_service.rs)
- Updated all sync methods to return `Result<T, SyncError>`
- Added `failed_mutations` queue to `ItemStore`
- Classified errors in all sync handlers
- Added public API: `failed_mutations()`, `clear_failed_mutations()`, `retry_failed_mutations()`

**Results:**
- ✅ Foreign key violations detected and parsed
- ✅ Missing list ID extracted from error message
- ✅ Non-retriable errors moved to failed queue
- ✅ **Infinite retry loop eliminated**
- ✅ Backend no longer spammed with failing mutations

**Test Results:**
```
Before: Backend received foreign key error every 5 seconds (infinite loop)
After:  Backend receives error ONCE, then mutations move to failed queue
```

---

## Step 2: Implement Dependency-Ordered Mutation Sync

### Goal
Ensure list creation mutations sync before item mutations for that list.

### Current Problem
Mutations sync in creation order, not dependency order. If a list creation fails or is lost, all subsequent items for that list fail with foreign key errors.

### Solution

#### 2.1 Add List Mutations to Pending Queue

**Change:** Currently, lists bypass the mutation queue and use direct HTTP POST.

**Implementation:**
```rust
// store.rs::create_list()
// BEFORE:
leptos::task::spawn_local(async move {
    Request::post(&url).json(&request_body).send().await
});

// AFTER:
self.pending_mutations.update(|pending| {
    pending.push(Mutation::ListAdd(list));
});
```

**Files to modify:**
- `crates/frontend/src/store.rs`:
  - `create_list()` - Add to pending queue instead of direct POST
  - `delete_list()` - Add ListDelete mutation to queue
  - Update `pending_mutations` type from `Vec<ItemMutation>` to `Vec<Mutation>`
- `crates/frontend/src/db_service.rs`:
  - Update `SavePendingMutations` to handle `Vec<Mutation>`
  - Update `LoadPendingMutations` to return `Vec<Mutation>`

**Migration:** Need to handle existing `Vec<ItemMutation>` in IndexedDB. Options:
1. Clear pending mutations on upgrade (safest, data loss acceptable since they're pending)
2. Convert `ItemMutation` to `Mutation::Item*` on load

#### 2.2 Sort Mutations by Dependency

**Change:** Before syncing, sort mutations to ensure dependencies are satisfied.

**Implementation:**
```rust
fn sort_mutations_by_dependency(mutations: &mut Vec<Mutation>) {
    mutations.sort_by_key(|m| match m {
        // Lists first (priority 0)
        Mutation::ListAdd(_) => (0, 0),
        Mutation::ListUpdateName { .. } => (0, 1),
        Mutation::ListUpdatePosition { .. } => (0, 2),

        // Items second (priority 1)
        Mutation::ItemAdd(_) => (1, 0),
        Mutation::ItemUpdateTitle { .. } => (1, 1),
        Mutation::ItemSetComplete { .. } => (1, 2),
        Mutation::ItemUpdatePosition { .. } => (1, 3),

        // Deletes last (priority 2)
        Mutation::ItemDelete(_) => (2, 0),
        Mutation::ListDelete(_) => (2, 1),
    });
}
```

**Files to modify:**
- `crates/frontend/src/store.rs`:
  - Add `sort_mutations_by_dependency()` helper
  - Call before sending to `sync.sync()`

#### 2.3 Update Backend to Accept Unified Mutations

**Change:** Backend `/api/sync` currently only accepts `Vec<ItemMutation>`.

**Implementation:**
```rust
// backend/src/models.rs
#[derive(Deserialize)]
pub struct SyncRequest {
    pub mutations: Vec<Mutation>, // Changed from Vec<ItemMutation>
    pub last_sync_timestamp: Option<i64>,
    pub device_id: Option<String>,
}
```

**Files to modify:**
- `crates/backend/src/models.rs`: Update `SyncRequest`
- `crates/backend/src/handlers.rs`: Update `sync_mutations()` to handle `Mutation` enum

### Test Procedure

**Setup:**
1. Clear IndexedDB and backend database
2. Stop backend

**Test:**
1. Create list "Shopping"
2. Add items "Milk", "Eggs", "Bread"
3. Update "Milk" title to "Whole Milk"
4. Delete "Eggs"
5. Create list "Todo"
6. Add items "Task 1", "Task 2"

**Verify Pending Queue:**
```javascript
// Browser console
indexedDB.open('database', 4).onsuccess = (e) => {
  const db = e.target.result;
  const tx = db.transaction(['pending_mutations'], 'readonly');
  const store = tx.objectStore('pending_mutations');
  store.get('pending').onsuccess = (e) => {
    console.log('Pending mutations:', e.target.result);
  };
};
```

Expected order:
1. `ListAdd("Shopping")`
2. `ListAdd("Todo")`
3. `ItemAdd("Milk")`
4. `ItemAdd("Eggs")`
5. `ItemAdd("Bread")`
6. `ItemAdd("Task 1")`
7. `ItemAdd("Task 2")`
8. `ItemUpdateTitle("Milk" → "Whole Milk")`
9. `ItemDelete("Eggs")`

**Test Sync:**
7. Start backend
8. Wait 5 seconds for periodic sync
9. Check backend logs - should process in dependency order
10. Verify no foreign key errors

**Success Criteria:**
- ✅ All mutations sync successfully
- ✅ No foreign key errors
- ✅ Backend database has correct final state
- ✅ Mutations processed in dependency order

---

## Step 3: Fix List Deletion Cleanup

### Goal
When deleting a list, remove ALL pending mutations referencing that list (not just `Add`).

### Current Problem
```rust
// store.rs::delete_list() - INCOMPLETE
mutations.retain(|mutation| {
    match mutation {
        ItemMutation::Add(item) => item.list_id != list_id,
        _ => true, // ❌ Keeps UpdateTitle, SetComplete, etc.
    }
});
```

If items were synced and then modified, those update mutations remain in the queue.

### Solution

**Implementation:**
```rust
// store.rs::delete_list()
self.pending_mutations.update(|mutations| {
    let original_len = mutations.len();

    mutations.retain(|mutation| {
        match mutation {
            // Remove list mutations for this list
            Mutation::ListAdd(list) => list.id != list_id,
            Mutation::ListUpdateName { id, .. } => *id != list_id,
            Mutation::ListUpdatePosition { id, .. } => *id != list_id,
            Mutation::ListDelete(id) => *id != list_id,

            // Remove item mutations for this list
            Mutation::ItemAdd(item) => item.list_id != list_id,
            Mutation::ItemUpdateTitle { id, .. } => {
                // Need to check if item belongs to deleted list
                self.items.with_untracked(|items| {
                    items.iter()
                        .find(|i| i.id == *id)
                        .map(|i| i.list_id != list_id)
                        .unwrap_or(true) // Keep if item not found
                })
            }
            Mutation::ItemSetComplete { id, .. } => {
                self.items.with_untracked(|items| {
                    items.iter()
                        .find(|i| i.id == *id)
                        .map(|i| i.list_id != list_id)
                        .unwrap_or(true)
                })
            }
            Mutation::ItemUpdatePosition { id, .. } => {
                self.items.with_untracked(|items| {
                    items.iter()
                        .find(|i| i.id == *id)
                        .map(|i| i.list_id != list_id)
                        .unwrap_or(true)
                })
            }
            Mutation::ItemDelete(id) => {
                // Check deleted items cache or assume it's safe to keep
                true // Can't determine list_id for deleted items
            }
        }
    });

    let removed = original_len - mutations.len();
    if removed > 0 {
        debug_log!("🗑️  Cleaned up {} mutations for deleted list", removed);
    }
});
```

**Files to modify:**
- `crates/frontend/src/store.rs`: Update `delete_list()` cleanup logic

### Test Procedure

**Setup:**
1. Start backend
2. Create list "Temp"
3. Add items "A", "B", "C"
4. Wait for sync to complete
5. Stop backend

**Test:**
6. Mark "A" as completed (creates `SetComplete` mutation)
7. Update "B" title to "B Updated" (creates `UpdateTitle` mutation)
8. Reorder "C" (creates `UpdatePosition` mutation)
9. Verify pending queue has 3 mutations

**Verify:**
```javascript
// Check pending mutations before delete
// Should show: SetComplete(A), UpdateTitle(B), UpdatePosition(C)
```

10. Delete list "Temp"

**Verify Cleanup:**
```javascript
// Check pending mutations after delete
// Should show: EMPTY (all 3 mutations removed)
```

11. Start backend
12. Wait 5 seconds
13. Verify no sync attempts (pending queue is empty)

**Success Criteria:**
- ✅ All mutation types removed (not just Add)
- ✅ No orphaned mutations remain
- ✅ Backend never receives mutations for deleted list

---

## Step 4: Add List Mutations to Pending Queue

### Goal
Sync list creation through the same mutation queue as items for atomic sync.

### Current Problem
Lists and items use different sync paths:
- Lists: Direct POST to `/api/lists` (can fail silently)
- Items: Batched via `/api/sync` (queued and persistent)

This causes race conditions where items are created before their list finishes syncing.

### Solution
See Step 2.1 for implementation details. This step is included in Step 2.

---

## Step 5: Implement Exponential Backoff

### Goal
Prevent spamming the backend when sync fails with retriable errors.

### Current Problem
Failed retriable mutations retry every 5 seconds indefinitely.

### Solution

**Implementation:**
```rust
// store.rs
pub struct ItemStore {
    // ... existing fields ...
    retry_counts: RwSignal<HashMap<MutationId, u32>>,
}

impl ItemStore {
    fn get_backoff_delay(&self, mutation_id: &MutationId) -> u32 {
        let retry_count = self.retry_counts.with_untracked(|counts| {
            counts.get(mutation_id).copied().unwrap_or(0)
        });

        // Exponential backoff: 5s, 10s, 20s, 40s, capped at 60s
        let delay = 5000 * 2u32.pow(retry_count);
        delay.min(60000)
    }

    fn should_retry(&self, mutation_id: &MutationId) -> bool {
        let retry_count = self.retry_counts.with_untracked(|counts| {
            counts.get(mutation_id).copied().unwrap_or(0)
        });

        retry_count < 5 // Max 5 retries
    }

    fn record_retry(&self, mutation_id: &MutationId) {
        self.retry_counts.update(|counts| {
            *counts.entry(*mutation_id).or_insert(0) += 1;
        });
    }

    fn reset_retry_count(&self, mutation_id: &MutationId) {
        self.retry_counts.update(|counts| {
            counts.remove(mutation_id);
        });
    }
}

// Unique ID for each mutation (for tracking retries)
#[derive(Hash, Eq, PartialEq, Clone, Copy)]
struct MutationId(Uuid);

impl From<&Mutation> for MutationId {
    fn from(m: &Mutation) -> Self {
        MutationId(m.target_id())
    }
}
```

**Files to modify:**
- `crates/frontend/src/store.rs`:
  - Add `retry_counts` field
  - Add backoff logic to `start_periodic_sync()`
  - Track retry attempts per mutation

### Test Procedure

**Setup:**
1. Stop backend
2. Create item "Test"

**Test:**
3. Note first retry attempt (should be immediate)
4. Note second retry (should be ~5s later)
5. Note third retry (should be ~10s later)
6. Note fourth retry (should be ~20s later)
7. Note fifth retry (should be ~40s later)
8. After 5 retries, verify mutation moved to failed queue

**Expected Logs:**
```
0s:   📤 Syncing 1 mutations (attempt 1)
5s:   📤 Syncing 1 mutations (attempt 2, backoff: 5s)
15s:  📤 Syncing 1 mutations (attempt 3, backoff: 10s)
35s:  📤 Syncing 1 mutations (attempt 4, backoff: 20s)
75s:  📤 Syncing 1 mutations (attempt 5, backoff: 40s)
135s: ⚠️  Mutation failed permanently after 5 retries
```

**Success Criteria:**
- ✅ Retry delays increase exponentially
- ✅ Delays capped at 60s
- ✅ After 5 retries, mutation moves to failed queue
- ✅ Backend spam reduced significantly

---

## Step 6: Add Orphaned Mutation Detection and Auto-Fix

### Goal
Detect mutations referencing non-existent lists and automatically inject list creation mutations.

### Current Problem
Foreign key errors occur when:
1. List creation failed/was lost
2. Items for that list are queued
3. Sync fails forever with "list does not exist"

### Solution

**Implementation:**
```rust
// store.rs
impl ItemStore {
    fn handle_foreign_key_error(&self, error: &SyncError, mutations: &[Mutation]) {
        if let SyncError::ForeignKeyViolation { missing_list_id: Some(list_id), .. } = error {
            debug_log!("🔍 Detected foreign key violation for list {}", list_id);

            // Check if list exists locally
            let local_list = self.lists.with_untracked(|lists| {
                lists.iter().find(|l| l.id == *list_id).cloned()
            });

            if let Some(list) = local_list {
                debug_log!("✨ Auto-fixing: Injecting ListAdd mutation for {}", list.name);

                // Inject ListAdd mutation at the front of pending queue
                self.pending_mutations.update(|pending| {
                    pending.insert(0, Mutation::ListAdd(list.clone()));
                });

                // Persist updated queue
                self.pending_mutations.with_untracked(|pending| {
                    self.db.with_value(|db| {
                        db.save_pending_mutations(pending.clone());
                    });
                });

                debug_log!("🔄 Triggering immediate retry with list mutation");
                // Don't move to failed queue - retry immediately
            } else {
                debug_log!("⚠️  List {} not found locally - discarding orphaned mutations", list_id);

                // Remove mutations for non-existent list
                self.pending_mutations.update(|pending| {
                    pending.retain(|m| {
                        match m {
                            Mutation::ItemAdd(item) => item.list_id != *list_id,
                            _ => true,
                        }
                    });
                });
            }
        }
    }
}

// Update periodic sync to use auto-fix
fn start_periodic_sync(&self) {
    // ... in error handler ...
    Err(e) => {
        if let SyncError::ForeignKeyViolation { .. } = &e {
            // Try auto-fix first
            store_copy.handle_foreign_key_error(&e, &mutations);
            // Don't move to failed queue yet - retry will happen
        } else if !e.is_retriable() {
            // Non-fixable errors go to failed queue
            // ... existing logic ...
        }
    }
}
```

**Files to modify:**
- `crates/frontend/src/store.rs`:
  - Add `handle_foreign_key_error()` method
  - Update error handling in `start_periodic_sync()` and `trigger_immediate_sync()`

### Test Procedure

**Setup:**
1. Start backend
2. Create list "Local Only" via frontend
3. Manually prevent list sync (browser DevTools → Network → Block pattern `*/lists`)
4. Add items "X", "Y", "Z"
5. Stop backend
6. Clear backend database lists table: `sqlite3 grocery_list.db "DELETE FROM lists WHERE name='Local Only'"`

**Test:**
7. Start backend
8. Re-enable network (remove block pattern)
9. Wait for sync

**Expected Logs:**
```
📤 Syncing mutations to server
❌ Foreign key error: list abc-123 does not exist
🔍 Detected foreign key violation for list abc-123
✨ Auto-fixing: Injecting ListAdd mutation for "Local Only"
🔄 Triggering immediate retry with list mutation
📤 Syncing mutations to server
✅ Sync successful
```

**Verify:**
10. Check backend database: `sqlite3 grocery_list.db "SELECT * FROM lists WHERE name='Local Only'"`
11. Should show the list
12. Check items: `sqlite3 grocery_list.db "SELECT * FROM items WHERE list_id=..."`
13. Should show "X", "Y", "Z"

**Success Criteria:**
- ✅ Foreign key error detected
- ✅ Missing list found locally
- ✅ ListAdd mutation injected automatically
- ✅ Retry succeeds
- ✅ All data synced correctly

---

## Step 7: Add Sync Status UI

### Goal
Show users when sync is broken and allow manual intervention.

### Current Problem
Sync failures are logged but not surfaced to users. They have no visibility into sync status.

### Solution

**Implementation:**

#### 7.1 Add Sync Status Signal

```rust
// store.rs
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SyncStatus {
    Idle,
    Syncing,
    Error(StoredValue<SyncError>),
}

pub struct ItemStore {
    // ... existing fields ...
    sync_status: RwSignal<SyncStatus>,
}

impl ItemStore {
    // Update status in sync handlers
    fn start_periodic_sync(&self) {
        // ... in sync callback ...
        Ok(_) => {
            self.sync_status.set(SyncStatus::Idle);
        }
        Err(e) => {
            self.sync_status.set(SyncStatus::Error(StoredValue::new(e)));
        }
    }
}
```

#### 7.2 Add UI Component

```rust
// frontend/src/components/sync_status.rs
#[component]
pub fn SyncStatus(store: ItemStore) -> impl IntoView {
    let sync_status = store.sync_status;
    let failed_mutations = store.failed_mutations();

    view! {
        <div class="sync-status">
            <Show
                when=move || matches!(sync_status.get(), SyncStatus::Error(_))
                fallback=|| view! {
                    <span class="status-ok">"✓ Synced"</span>
                }
            >
                <div class="status-error">
                    <span class="error-icon">"⚠ Sync Error"</span>
                    <button on:click=move |_| {
                        store.retry_failed_mutations();
                    }>
                        "Retry Now"
                    </button>
                </div>
            </Show>

            <Show when=move || !failed_mutations.get().is_empty()>
                <div class="failed-mutations">
                    <p>{move || format!("{} mutations failed", failed_mutations.get().len())}</p>
                    <button on:click=move |_| {
                        store.clear_failed_mutations();
                    }>
                        "Dismiss"
                    </button>
                </div>
            </Show>
        </div>
    }
}
```

**Files to modify:**
- `crates/frontend/src/store.rs`: Add `sync_status` field and getter
- `crates/frontend/src/components/sync_status.rs`: New file
- `crates/frontend/src/components/mod.rs`: Export `SyncStatus`
- `crates/frontend/src/components/app.rs`: Include `<SyncStatus />` in header

**CSS (public/style.css):**
```css
.sync-status {
    padding: 8px 16px;
    border-radius: 4px;
    font-size: 14px;
}

.status-ok {
    color: #4caf50;
}

.status-error {
    background: #fff3e0;
    border: 1px solid #ff9800;
    padding: 12px;
    display: flex;
    justify-content: space-between;
    align-items: center;
}

.error-icon {
    color: #ff9800;
    font-weight: bold;
}

.failed-mutations {
    margin-top: 8px;
    padding: 8px;
    background: #ffebee;
    border: 1px solid #f44336;
    border-radius: 4px;
}
```

### Test Procedure

**Setup:**
1. Start backend and frontend
2. Create item

**Test Idle State:**
3. Verify header shows: "✓ Synced" in green

**Test Error State:**
4. Stop backend
5. Create item
6. Wait 5 seconds
7. Verify header shows: "⚠ Sync Error" with "Retry Now" button

**Test Failed Mutations:**
8. Start backend
9. Wait for foreign key error
10. Verify shows: "2 mutations failed" with "Dismiss" button

**Test Retry:**
11. Click "Retry Now"
12. Verify mutations move back to pending queue
13. If auto-fix works, should sync successfully

**Test Dismiss:**
14. Click "Dismiss"
15. Verify failed mutations cleared
16. Error indicator disappears

**Success Criteria:**
- ✅ Status indicator visible in UI
- ✅ Shows correct state (Idle/Syncing/Error)
- ✅ Failed mutations count displayed
- ✅ Retry button works
- ✅ Dismiss button works

---

## Implementation Priority

Recommended order for maximum impact:

1. **Step 1** ✅ (COMPLETE) - Error detection foundation
2. **Step 3** - Quick win, prevents orphaned mutations
3. **Step 2** - Critical for preventing foreign key errors
4. **Step 6** - Handles edge cases automatically
5. **Step 5** - Polish, reduces backend load
6. **Step 7** - User-facing improvements

---

## Testing Strategy

### Unit Tests
- Error classification logic
- Mutation sorting by dependency
- Backoff calculation
- Auto-fix detection

### Integration Tests
1. **Offline → Online Transition**
   - Create data offline
   - Bring backend online
   - Verify all data syncs correctly

2. **Multi-Device Sync**
   - Create list on Device A
   - Create items on Device A
   - Verify Device B receives updates
   - Create items on Device B
   - Verify Device A receives updates

3. **Failure Recovery**
   - Simulate foreign key error
   - Verify auto-fix kicks in
   - Verify final state is correct

4. **Concurrent Modifications**
   - Modify same item on two devices
   - Verify LWW (Last-Write-Wins) resolves correctly

### Manual Testing Checklist
- [ ] Offline item creation syncs when online
- [ ] Offline list creation syncs when online
- [ ] List deletion cleans up all mutations
- [ ] Foreign key errors auto-fix
- [ ] Network errors retry with backoff
- [ ] Failed mutations appear in UI
- [ ] Retry button works
- [ ] Browser reload preserves pending/failed queues
- [ ] WebSocket reconnects automatically
- [ ] Multi-tab sync works

---

## Performance Considerations

### IndexedDB Schema
After Step 2, pending mutations will be `Vec<Mutation>` instead of `Vec<ItemMutation>`. This is a breaking change.

**Migration Strategy:**
```rust
// On first load after upgrade
db.load_pending_mutations({
    move |mutations| {
        if mutations.is_empty() {
            // Check old format
            // Try to load as Vec<ItemMutation>
            // Convert to Vec<Mutation>
            // Save in new format
        }
    }
});
```

### Mutation Queue Size
- Max pending mutations: ~1000 (reasonable for offline usage)
- If exceeded, show warning to user
- Consider compaction: merge multiple position updates into one

### Network Efficiency
- Batch mutations in single request (already implemented)
- Consider compression for large batches (future optimization)
- WebSocket for real-time, HTTP fallback for reliability (already implemented)

---

## Known Edge Cases

### 1. List Deleted While Items Pending
**Scenario:** List deleted on Device A, items still pending on Device B

**Current Behavior:** Items sync, create foreign key error

**Solution (Step 3):** Cleanup logic removes pending items when list deleted

### 2. Concurrent List Creation
**Scenario:** Same list created on two devices with different IDs

**Current Behavior:** Two lists created

**Solution:** Out of scope. User must merge manually. Future: conflict resolution by name.

### 3. Position Conflicts
**Scenario:** Multiple devices reorder same items concurrently

**Current Behavior:** LWW wins, may cause unexpected order

**Solution:** Working as designed. Fractional positions minimize conflicts.

### 4. WebSocket vs HTTP Race
**Scenario:** Mutation sent via WebSocket, also queued for HTTP

**Current Behavior:** Mutation received back from WebSocket, removed from queue

**Solution:** Already handled by deduplication logic in `mutations_equal()`

---

## Metrics to Track

After implementing all steps, track:
- **Sync success rate**: % of mutations that sync without error
- **Average retry count**: Before mutation succeeds or fails permanently
- **Foreign key error rate**: Should approach 0% after auto-fix
- **Failed mutation queue size**: Should stay small (<10)
- **Time to sync**: After coming online (target: <5 seconds)

---

## Rollback Plan

Each step is independent and can be rolled back:

**Step 1:** Revert sync_service.rs and store.rs changes
**Step 2:** Revert to `Vec<ItemMutation>`, clear pending queue
**Step 3:** Keep old cleanup logic
**Step 5:** Remove backoff, keep 5s fixed interval
**Step 6:** Disable auto-fix, mark foreign key as non-retriable
**Step 7:** Hide UI components

---

## Documentation Updates

After completion, update:
- [ ] CLAUDE.md - Sync architecture section
- [ ] README.md - Offline functionality
- [ ] Architecture diagram - Add error handling flow
- [ ] API docs - SyncError types
- [ ] User guide - Sync status indicator

---

## Future Enhancements (Out of Scope)

These are good ideas but not required for correctness:

1. **Conflict Resolution UI**
   - Show conflicting changes to user
   - Let user choose which version to keep

2. **Sync Analytics**
   - Dashboard showing sync health
   - Historical failure rate

3. **Smart Retry**
   - Detect when backend comes online (beyond network check)
   - Immediate retry instead of waiting for next interval

4. **Mutation Compression**
   - Merge consecutive position updates
   - Merge title edits into single mutation

5. **Partial Sync**
   - Sync only changed lists/items
   - Don't refetch everything on startup

6. **WebSocket Heartbeat**
   - Detect stale connections faster
   - Reduce reconnection delay

---

**End of Plan**
