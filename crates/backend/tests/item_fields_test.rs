//! Notes, independent per-field conflict resolution, and the migration that introduced them.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::create_token,
    db::{COMPACT_AFTER_MS, Database},
    router::{RouterOptions, build_router},
    state::AppState,
};
use shared::{FieldTimes, Item, ItemField, List, MAX_NOTES_LEN, Mutation, Permission, SyncResponse, merge_items_lww};
use tower::ServiceExt;
use uuid::Uuid;

async fn app_with_item() -> (Router, AppState, String, Item) {
    let state = AppState::new(Database::new(":memory:").await.unwrap());
    let app = build_router(state.clone(), RouterOptions::default());
    let list = List::new("Groceries", "a0", false);
    let milk = Item::new_with_timestamp(list.id, "Milk", "a0", 100);
    let token = create_token(state.db.pool(), list.id, Permission::Write, None, None)
        .await
        .unwrap()
        .token;
    apply(&state.db, &[Mutation::ListAdd(list), Mutation::ItemAdd(milk.clone())]).await;
    (app, state, token, milk)
}

async fn apply(db: &Database, mutations: &[Mutation]) {
    for m in mutations {
        db.apply_mutation(m, 1, "d", 0).await.unwrap();
    }
}

async fn stored(db: &Database, id: Uuid) -> Item {
    db.get_item(id).await.unwrap().unwrap().to_item()
}

fn set_title(item: &Item, title: &str, updated_at: i64) -> Mutation {
    Mutation::ItemSet {
        id: item.id,
        list_id: item.list_id,
        field: ItemField::Title(title.into()),
        updated_at,
    }
}

fn set_complete(item: &Item, completed: bool, updated_at: i64) -> Mutation {
    Mutation::ItemSet {
        id: item.id,
        list_id: item.list_id,
        field: ItemField::Completed(completed),
        updated_at,
    }
}

fn set_notes(item: &Item, notes: &str, updated_at: i64) -> Mutation {
    Mutation::ItemSet {
        id: item.id,
        list_id: item.list_id,
        field: ItemField::Notes(notes.into()),
        updated_at,
    }
}

fn set_position(item: &Item, position: &str, updated_at: i64) -> Mutation {
    Mutation::ItemSet {
        id: item.id,
        list_id: item.list_id,
        field: ItemField::Position(position.into()),
        updated_at,
    }
}

async fn post(app: &Router, uri: &str, token: &str, body: serde_json::Value) -> (StatusCode, Vec<u8>) {
    let resp = app
        .clone()
        .oneshot(
            Request::post(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec())
}

#[tokio::test]
async fn edits_to_different_fields_all_survive_whatever_order_they_arrive_in() {
    let (_, state, _, milk) = app_with_item().await;
    apply(
        &state.db,
        &[
            set_complete(&milk, true, 140),
            set_notes(&milk, "2 litres\n\tsemi-skimmed", 120),
            set_position(&milk, "a5", 130),
            set_title(&milk, "Oat milk", 110),
        ],
    )
    .await;

    let item = stored(&state.db, milk.id).await;
    assert_eq!((item.title.as_str(), item.completed), ("Oat milk", true));
    assert_eq!(
        (item.notes.as_str(), item.position.as_str()),
        ("2 litres\n\tsemi-skimmed", "a5")
    );
    assert_eq!(item.updated_at, 140);
}

#[tokio::test]
async fn server_client_replay_and_snapshot_merge_agree() {
    let (_, state, _, milk) = app_with_item().await;
    let mine = [
        set_notes(&milk, "mine", 130),
        set_title(&milk, "mine", 110),
        set_complete(&milk, true, 120),
    ];
    let theirs = [
        set_notes(&milk, "theirs", 125),
        set_title(&milk, "theirs", 115),
        set_complete(&milk, false, 120),
        set_position(&milk, "a3", 100),
    ];
    let mut offline = vec![milk.clone()];
    mine.iter().for_each(|m| m.apply_to_items(&mut offline));

    apply(&state.db, &mine).await;
    apply(&state.db, &theirs).await;
    let server = state.db.snapshot(milk.list_id).await.unwrap().unwrap().0.items;

    let mut replayed = Vec::new();
    for (m, _) in state.db.mutations_after(milk.list_id, 0).await.unwrap() {
        m.apply_to_items(&mut replayed);
    }
    assert_eq!(replayed, server);
    assert_eq!(merge_items_lww(offline, server.clone()), server);
    assert_eq!(
        (server[0].title.as_str(), server[0].notes.as_str(), server[0].completed),
        ("theirs", "mine", true)
    );
    assert_eq!(server[0].position, "a0", "a tie keeps the row");
}

#[tokio::test]
async fn a_mutation_naming_another_list_cannot_touch_the_item() {
    let (_, state, _, milk) = app_with_item().await;
    let list = List::new("Mine", "a1", false);
    let forged = Item {
        list_id: list.id,
        ..milk.clone()
    };
    let attack = [
        set_title(&forged, "x", 900),
        set_complete(&forged, true, 900),
        set_position(&forged, "a9", 900),
        set_notes(&forged, "x", 900),
        Mutation::ItemDelete {
            id: milk.id,
            list_id: list.id,
        },
    ];
    let mut on_a_client = vec![milk.clone()];
    attack.iter().for_each(|m| m.apply_to_items(&mut on_a_client));
    apply(&state.db, &[Mutation::ListAdd(list)]).await;
    for m in &attack {
        assert!(state.db.apply_mutation(m, 1, "d", 0).await.is_err());
    }
    assert_eq!(stored(&state.db, milk.id).await, milk);
    assert_eq!(on_a_client, vec![milk.clone()]);

    apply(&state.db, &[set_notes(&milk, "2 litres", 200)]).await;
    state
        .db
        .compact(COMPACT_AFTER_MS + 2, COMPACT_AFTER_MS, 0)
        .await
        .unwrap();
    let log = state.db.mutations_after(milk.list_id, 0).await.unwrap();
    assert_eq!(log.len(), 3, "nor get the item's own history compacted away");
}

#[tokio::test]
async fn compaction_keeps_the_winning_update_even_when_a_stale_one_arrived_later() {
    let (_, state, _, milk) = app_with_item().await;
    apply(
        &state.db,
        &[
            set_notes(&milk, "first", 110),
            set_notes(&milk, "winner", 130),
            set_notes(&milk, "late and stale", 120),
            set_notes(&milk, "late tie", 130),
        ],
    )
    .await;

    let stats = state
        .db
        .compact(COMPACT_AFTER_MS + 2, COMPACT_AFTER_MS, 0)
        .await
        .unwrap();
    assert_eq!(stats.superseded, 2, "the newest row stays, so its number is not reused");

    let mut replayed = Vec::new();
    for (m, _) in state.db.mutations_after(milk.list_id, 0).await.unwrap() {
        m.apply_to_items(&mut replayed);
    }
    assert_eq!(replayed, vec![stored(&state.db, milk.id).await]);
    assert_eq!(replayed[0].notes, "winner");
}

#[tokio::test]
async fn sync_carries_notes_and_rejects_invalid_ones() {
    let (app, _, token, milk) = app_with_item().await;
    let full = "\u{1F95B}".repeat(MAX_NOTES_LEN);
    let sync = |notes: &str| serde_json::json!({ "mutations": [set_notes(&milk, notes, 200)], "since": null });

    for bad in ["a\u{0}b".to_string(), "a\rb".to_string(), format!("{full}x")] {
        let (status, _) = post(&app, "/api/sync", &token, sync(&bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, body) = post(&app, "/api/sync", &token, sync(&full)).await;
    assert_eq!(status, StatusCode::OK);
    let response: SyncResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(response.snapshot.unwrap().items[0].notes, full);
}

#[tokio::test]
async fn rest_endpoints_read_and_write_notes() {
    let (app, state, token, milk) = app_with_item().await;
    let full = "\u{1F95B}".repeat(MAX_NOTES_LEN);

    let (status, body) = post(
        &app,
        &format!("/api/items/{}", milk.id),
        &token,
        serde_json::json!({ "notes": full, "completed": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a full note must fit the item body limit");
    let returned: Item = serde_json::from_slice(&body).unwrap();
    assert_eq!(returned, stored(&state.db, milk.id).await);
    assert_eq!((returned.notes.len(), returned.completed), (full.len(), true));
    assert_eq!(returned.field_times.title, 100, "untouched fields keep their time");
    assert_eq!(state.db.list_cursor(milk.list_id).await.unwrap(), 4);

    let (status, body) = post(
        &app,
        "/api/items",
        &token,
        serde_json::json!({ "title": "Eggs", "notes": "free range\nx12" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let eggs: Item = serde_json::from_slice(&body).unwrap();
    assert_eq!(stored(&state.db, eggs.id).await.notes, "free range\nx12");

    let (status, _) = post(
        &app,
        &format!("/api/items/{}", milk.id),
        &token,
        serde_json::json!({ "notes": "a\rb" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// The schema as it was before items had notes, with a list, two items and their log.
async fn write_old_database(url: &str, list_id: Uuid, milk: Uuid, eggs: Uuid) {
    let pool = sqlx::SqlitePool::connect(url).await.unwrap();
    for ddl in [
        "CREATE TABLE lists (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL, position TEXT NOT NULL, is_default INTEGER NOT NULL DEFAULT 0,
            compaction_floor INTEGER NOT NULL DEFAULT 0)",
        "CREATE TABLE items (id TEXT PRIMARY KEY, list_id TEXT NOT NULL, title TEXT NOT NULL,
            completed INTEGER NOT NULL DEFAULT 0, position TEXT NOT NULL, created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL, FOREIGN KEY (list_id) REFERENCES lists(id) ON DELETE CASCADE)",
        "CREATE TABLE mutations (id INTEGER PRIMARY KEY AUTOINCREMENT, mutation_type TEXT NOT NULL,
            target_id TEXT NOT NULL, list_id TEXT, data TEXT NOT NULL, timestamp INTEGER NOT NULL,
            device_id TEXT NOT NULL, sequence_number INTEGER NOT NULL, list_seq INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO lists VALUES (?, 'Groceries', 1, 1, 'a0', 0, 0)")
        .bind(list_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    for (id, title, completed, position, updated_at) in [(milk, "Milk", 0, "a0", 200), (eggs, "Eggs", 1, "a1", 300)] {
        sqlx::query("INSERT INTO items VALUES (?, ?, ?, ?, ?, 50, ?)")
            .bind(id.to_string())
            .bind(list_id.to_string())
            .bind(title)
            .bind(completed)
            .bind(position)
            .bind(updated_at)
            .execute(&pool)
            .await
            .unwrap();
    }
    // The completion at 150 lost to the title written at 200 under the old whole-row rule.
    let log = [
        (
            "ItemAdd",
            format!(
                r#"{{"ItemAdd":{{"id":"{milk}","list_id":"{list_id}","title":"Mlik","completed":false,"position":"a0","updated_at":100}}}}"#
            ),
        ),
        (
            "ItemSetTitle",
            format!(
                r#"{{"ItemSet":{{"id":"{milk}","list_id":"{list_id}","field":{{"Title":"Milk"}},"updated_at":200}}}}"#
            ),
        ),
        (
            "ItemSetCompleted",
            format!(
                r#"{{"ItemSet":{{"id":"{milk}","list_id":"{list_id}","field":{{"Completed":true}},"updated_at":150}}}}"#
            ),
        ),
    ];
    for (seq, (kind, data)) in log.iter().enumerate() {
        sqlx::query(
            "INSERT INTO mutations (mutation_type, target_id, list_id, data, timestamp, device_id, sequence_number, list_seq)
             VALUES (?, ?, ?, ?, 1, 'd', 0, ?)",
        )
        .bind(kind)
        .bind(milk.to_string())
        .bind(list_id.to_string())
        .bind(data)
        .bind(seq as i64 + 1)
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
}

#[tokio::test]
async fn an_old_database_keeps_its_items_and_gains_notes() {
    let path = std::env::temp_dir().join(format!("grab-anything-pre-notes-{}.db", Uuid::new_v4()));
    let url = format!("sqlite:{}?mode=rwc", path.display());
    let (list_id, milk, eggs) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    write_old_database(&url, list_id, milk, eggs).await;

    let db = Database::new(&url).await.unwrap();
    let items: Vec<Item> = db
        .get_items_for_list(list_id)
        .await
        .unwrap()
        .iter()
        .map(|i| i.to_item())
        .collect();
    let expected = |id, title: &str, completed, position: &str, at| Item {
        id,
        completed,
        ..Item::new_with_timestamp(list_id, title, position, at)
    };
    let migrated = vec![
        expected(milk, "Milk", false, "a0", 200),
        expected(eggs, "Eggs", true, "a1", 300),
    ];
    assert_eq!(items, migrated);
    assert_eq!(items[0].field_times, FieldTimes::all(200));

    assert_eq!(
        db.compaction_floor(list_id).await.unwrap(),
        3,
        "clients behind the migration resync from a snapshot, not from a log with rejected updates"
    );
    assert_eq!(
        db.mutations_after(list_id, 0).await.unwrap().len(),
        3,
        "old log rows still parse"
    );

    apply(&db, &[set_notes(&items[0], "2 litres", 250)]).await;
    db.pool().close().await;
    let reopened = Database::new(&url).await.unwrap();
    let item = stored(&reopened, milk).await;
    assert_eq!((item.title.as_str(), item.notes.as_str()), ("Milk", "2 litres"));
    assert_eq!(
        item.field_times,
        FieldTimes {
            notes: 250,
            ..FieldTimes::all(200)
        },
        "a second start must not backfill again"
    );
    assert_eq!(reopened.compaction_floor(list_id).await.unwrap(), 3);
    reopened.pool().close().await;
    let _ = std::fs::remove_file(&path);
}
