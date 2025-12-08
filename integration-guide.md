# Frontend-Backend Integration Guide

## Overview

Your grocery list app now has full CRDT-style synchronization between frontend and backend! Here's how it works:

## Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                        Frontend                              │
│                                                              │
│  ┌──────────┐    ┌──────────┐    ┌──────────────┐         │
│  │   UI     │───▶│  Store   │───▶│  IndexedDB   │         │
│  │Components│    │          │    │  (Offline)   │         │
│  └──────────┘    └─────┬────┘    └──────────────┘         │
│                        │                                     │
│                        │ Mutations                          │
│                        ▼                                     │
│                  ┌──────────────┐                           │
│                  │ SyncService  │                           │
│                  └──────┬───────┘                           │
│                         │                                    │
└─────────────────────────┼────────────────────────────────────┘
                          │
                          │ HTTP POST /api/sync
                          │ Every 5 seconds
                          │
┌─────────────────────────▼────────────────────────────────────┐
│                       Backend                                │
│                                                              │
│  ┌──────────────┐    ┌──────────┐    ┌────────────┐       │
│  │ Axum Router  │───▶│   DB     │───▶│  SQLite    │       │
│  │   /api/*     │    │ Service  │    │ (Durable)  │       │
│  └──────────────┘    └──────────┘    └────────────┘       │
│                                                              │
│  Mutation Log for CRDT sync + WebSocket broadcasts         │
└─────────────────────────────────────────────────────────────┘
```

## How Sync Works

### 1. **Local Changes**
When a user makes changes:
- UI updates immediately (optimistic)
- Mutation saved to IndexedDB
- Mutation queued for sync

### 2. **Periodic Sync** (Every 5 seconds)
- Frontend sends pending mutations to backend
- Backend applies mutations to SQLite
- Backend returns newer mutations from other devices
- Frontend applies server mutations locally

### 3. **Conflict Resolution**
- Last-Write-Wins strategy (by timestamp)
- Server is source of truth
- Eventual consistency across all devices

## Files Created/Modified

### New Files
- `frontend/src/sync_service.rs` - HTTP sync service
- `INTEGRATION_GUIDE.md` - This file

### Modified Files
- `frontend/src/store.rs` - Integrated sync service
- `frontend/src/lib.rs` - Exported sync module
- `frontend/Cargo.toml` - Added `gloo-net` and `gloo-timers`
- `frontend/src/components/item_list_view.rs` - Creates sync service

## Testing the Integration

### 1. Start the Backend
```bash
cd backend
cargo run
```

Backend runs on `http://localhost:3000`

### 2. Build and Serve Frontend

**Option A: Development (with hot reload)**
```bash
cd frontend
trunk serve
```
Frontend runs on `http://localhost:8080`

**Option B: Production Build**
```bash
cd frontend
trunk build --release
```
Then access via backend at `http://localhost:3000`

### 3. Test Cross-Device Sync

1. Open the app in two browser windows
2. Add an item in window 1
3. Within 5 seconds, it should appear in window 2!
4. Try toggling completion, editing titles, deleting items

### 4. Test Offline Support

1. Open DevTools → Network → Toggle "Offline"
2. Add/edit items (stored in IndexedDB)
3. Toggle back "Online"
4. Within 5 seconds, changes sync to server!

## API Endpoints Used

### `GET /api/items`
- Fetches all items from server
- Called once on app startup

### `POST /api/sync`
Request:
```json
{
  "mutations": [
    {"type": "Add", "id": "...", "title": "Milk", "completed": false},
    {"type": "ToggleComplete", "id": "..."}
  ],
  "last_sync_timestamp": 1234567890,
  "device_id": null
}
```

Response:
```json
{
  "mutations": [
    {"type": "Add", "id": "...", "title": "Bread", "completed": false}
  ],
  "timestamp": 1234567900
}
```

## Future Enhancements

### Immediate Improvements
- [ ] Add loading/syncing indicator in UI
- [ ] Show sync errors to user
- [ ] Generate and persist device_id
- [ ] Add manual "Sync Now" button

### Advanced Features
- [ ] WebSocket for real-time sync (< 1 second latency)
- [ ] Proper CRDT with Automerge or Yjs
- [ ] User authentication and per-user lists
- [ ] Share lists with other users
- [ ] Offline queue with retry logic
- [ ] Conflict resolution UI for complex cases

## Troubleshooting

### "Failed to fetch" errors
- Make sure backend is running on port 3000
- Check CORS is enabled (already configured)
- Verify `API_BASE` in `sync_service.rs` matches your backend URL

### Items don't sync
- Check browser console for errors
- Verify network requests in DevTools
- Check backend logs for errors
- Ensure SQLite database is writable

### Duplicate items
- This can happen with LWW conflicts
- Clear IndexedDB: DevTools → Application → IndexedDB → Delete
- Clear SQLite: Delete `grocery.db` and restart backend

## Performance Notes

- **Sync interval**: 5 seconds (configurable in `store.rs`)
- **Local storage**: IndexedDB (unlimited size)
- **Server storage**: SQLite (single file, no size limit)
- **Network**: Only sends changed items, not full state

Enjoy your fully synchronized grocery list! 🎉