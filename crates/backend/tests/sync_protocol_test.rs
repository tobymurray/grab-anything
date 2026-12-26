use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::create_token,
    db::{COMPACT_AFTER_MS, Database},
    rate_limit::RateLimits,
    router::{RouterOptions, build_router},
    state::AppState,
};
use shared::{Item, ItemField, List, ListField, Mutation, Permission, SyncResponse, fractional};
use tower::ServiceExt;
use uuid::Uuid;

async fn build_app() -> (Router, AppState) {
    let db = Database::new(":memory:").await.expect("in-memory DB");
    let state = AppState::new(db);
    let app = build_router(
        state.clone(),
        RouterOptions {
            rate_limits: RateLimits::disabled(),
            static_files_path: None,
        },
    );
    (app, state)
}

fn list(id: Uuid) -> List {
    List {
        id,
        name: "Groceries".to_string(),
        created_at: 1,
        updated_at: 1,
        position: fractional::first_key(),
        is_default: false,
    }
}

fn item(list_id: Uuid, title: &str, position: &str, updated_at: i64) -> Item {
    Item {
        id: Uuid::new_v4(),
        list_id,
        title: title.to_string(),
        completed: false,
        position: position.to_string(),
        notes: String::new(),
        updated_at,
        field_times: shared::FieldTimes::all(updated_at),
    }
}

async fn create_list(app: &Router, id: Uuid) {
    let body = serde_json::json!({ "list_id": id, "name": "Groceries", "position": fractional::first_key(), "is_default": false, "token": Uuid::new_v4().simple().to_string() });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/lists")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

async fn write_token(state: &AppState, list_id: Uuid) -> String {
    create_token(state.db.pool(), list_id, Permission::Write, None, None)
        .await
        .unwrap()
        .token
}

async fn sync(app: &Router, token: &str, mutations: Vec<Mutation>, since: Option<i64>) -> SyncResponse {
    let body = serde_json::json!({ "mutations": mutations, "since": since, "device_id": "test" });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn sequence_numbers_are_per_list_and_contiguous() {
    let (_, state) = build_app().await;
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    assert_eq!(
        state
            .db
            .apply_mutation(&Mutation::ListAdd(list(a)), 1, "d", 0)
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        state
            .db
            .apply_mutation(&Mutation::ListAdd(list(b)), 2, "d", 0)
            .await
            .unwrap(),
        Some(1)
    );
    let ia = item(a, "milk", "a0", 3);
    assert_eq!(
        state
            .db
            .apply_mutation(&Mutation::ItemAdd(ia.clone()), 3, "d", 0)
            .await
            .unwrap(),
        Some(2)
    );
    assert_eq!(
        state
            .db
            .apply_mutation(
                &Mutation::ItemSet {
                    id: ia.id,
                    list_id: a,
                    field: ItemField::Completed(true),
                    updated_at: 4
                },
                4,
                "d",
                0
            )
            .await
            .unwrap(),
        Some(3)
    );
    assert_eq!(state.db.list_cursor(a).await.unwrap(), 3);
    assert_eq!(state.db.list_cursor(b).await.unwrap(), 1);

    let after = state.db.mutations_after(a, 1).await.unwrap();
    assert_eq!(after.iter().map(|(_, seq)| *seq).collect::<Vec<_>>(), vec![2, 3]);
}

#[tokio::test]
async fn first_sync_returns_a_snapshot_not_history() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    let milk = item(list_id, "Milk", "a0", 10);
    let response = sync(
        &app,
        &token,
        vec![
            Mutation::ItemAdd(milk.clone()),
            Mutation::ItemSet {
                id: milk.id,
                list_id,
                field: ItemField::Title("Oat milk".into()),
                updated_at: 11,
            },
        ],
        Some(0),
    )
    .await;
    assert_eq!(response.cursor, 3, "ListAdd + ItemAdd + ItemSetTitle");
    assert!(response.snapshot.is_none());
    assert_eq!(
        response.mutations.len(),
        3,
        "since 0 replays everything after the floor"
    );

    let fresh = sync(&app, &token, vec![], None).await;
    assert!(fresh.mutations.is_empty(), "no history for a client with no cursor");
    assert!(!fresh.reset);
    assert_eq!(fresh.cursor, 3);
    let snapshot = fresh.snapshot.expect("snapshot");
    assert_eq!(snapshot.list.id, list_id);
    assert_eq!(snapshot.items.len(), 1);
    assert_eq!(snapshot.items[0].title, "Oat milk");

    let delta = sync(&app, &token, vec![], Some(3)).await;
    assert!(delta.mutations.is_empty());
    assert_eq!(delta.cursor, 3, "cursor holds when nothing changed");
}

#[tokio::test]
async fn client_behind_the_compaction_floor_gets_a_reset_snapshot() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;
    let milk = item(list_id, "Milk", "a0", 10);
    sync(&app, &token, vec![Mutation::ItemAdd(milk.clone())], Some(0)).await;

    let far_future = 10_i64.pow(15);
    let retention = 1;
    let stats = state.db.compact(far_future, COMPACT_AFTER_MS, retention).await.unwrap();
    assert_eq!(stats.expired, 2, "ListAdd and ItemAdd are both past retention");
    assert_eq!(state.db.compaction_floor(list_id).await.unwrap(), 2);

    let stale = sync(&app, &token, vec![], Some(1)).await;
    assert!(stale.reset, "a cursor below the floor must be reset");
    assert_eq!(stale.snapshot.unwrap().items[0].id, milk.id);
    assert_eq!(stale.cursor, 2, "an emptied log does not start numbering again");

    let current = sync(&app, &token, vec![], Some(2)).await;
    assert!(!current.reset, "a cursor at the floor may resume");
}

#[tokio::test]
async fn compaction_keeps_the_latest_update_per_target_and_tombstones() {
    let (_, state) = build_app().await;
    let list_id = Uuid::new_v4();
    let db = &state.db;
    db.apply_mutation(&Mutation::ListAdd(list(list_id)), 1_000, "d", 0)
        .await
        .unwrap();
    let keep = item(list_id, "keep", "a0", 1_000);
    let gone = item(list_id, "gone", "a1", 1_000);
    db.apply_mutation(&Mutation::ItemAdd(keep.clone()), 1_000, "d", 0)
        .await
        .unwrap();
    db.apply_mutation(&Mutation::ItemAdd(gone.clone()), 1_000, "d", 0)
        .await
        .unwrap();
    for (i, title) in ["one", "two", "three"].iter().enumerate() {
        db.apply_mutation(
            &Mutation::ItemSet {
                id: keep.id,
                list_id,
                field: ItemField::Title(title.to_string()),
                updated_at: 2_000 + i as i64,
            },
            2_000 + i as i64,
            "d",
            0,
        )
        .await
        .unwrap();
    }
    db.apply_mutation(
        &Mutation::ItemSet {
            id: gone.id,
            list_id,
            field: ItemField::Completed(true),
            updated_at: 2_100,
        },
        2_100,
        "d",
        0,
    )
    .await
    .unwrap();
    db.apply_mutation(&Mutation::ItemDelete { id: gone.id, list_id }, 2_200, "d", 0)
        .await
        .unwrap();

    let now = 2_200 + COMPACT_AFTER_MS + 1;
    let stats = db.compact(now, COMPACT_AFTER_MS, 0).await.unwrap();
    assert_eq!(stats.superseded, 2, "two of the three title updates are superseded");
    assert_eq!(
        stats.deleted_targets, 2,
        "the deleted item's add and completion are dropped"
    );
    assert_eq!(stats.expired, 0, "retention disabled");
    assert_eq!(
        db.compaction_floor(list_id).await.unwrap(),
        0,
        "compaction alone never moves the floor"
    );

    let remaining: Vec<Mutation> = db
        .mutations_after(list_id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|(m, _)| m)
        .collect();
    assert!(remaining.iter().any(|m| matches!(m, Mutation::ListAdd(_))));
    assert!(
        remaining
            .iter()
            .any(|m| matches!(m, Mutation::ItemAdd(i) if i.id == keep.id))
    );
    assert!(
        !remaining
            .iter()
            .any(|m| matches!(m, Mutation::ItemAdd(i) if i.id == gone.id))
    );
    let titles: Vec<&str> = remaining
        .iter()
        .filter_map(|m| match m {
            Mutation::ItemSet {
                field: ItemField::Title(title),
                ..
            } => Some(title.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(titles, vec!["three"]);
    assert!(
        remaining
            .iter()
            .any(|m| matches!(m, Mutation::ItemDelete { id, .. } if *id == gone.id))
    );

    let mut replayed: Vec<Item> = Vec::new();
    for m in &remaining {
        m.apply_to_items(&mut replayed);
    }
    let snapshot_items = db.snapshot(list_id).await.unwrap().unwrap().0.items;
    assert_eq!(
        replayed, snapshot_items,
        "the compacted log replays to the current state"
    );
}

#[tokio::test]
async fn numeric_positions_in_an_old_database_become_ordered_keys() {
    let db = Database::new(":memory:").await.unwrap();
    let list_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO lists (id, name, created_at, updated_at, position, is_default) VALUES (?, 'L', 1, 1, 2.5, 0)",
    )
    .bind(list_id.to_string())
    .execute(db.pool())
    .await
    .unwrap();
    for (title, position) in [("third", 30.0), ("first", 1.0), ("second", 2.5)] {
        sqlx::query(
            "INSERT INTO items (id, list_id, title, completed, position, created_at, updated_at) VALUES (?, ?, ?, 0, ?, 1, 1)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(list_id.to_string())
        .bind(title)
        .bind(position)
        .execute(db.pool())
        .await
        .unwrap();
    }

    let items = db.get_items_for_list(list_id).await.unwrap();
    assert!(
        items.iter().any(|i| !fractional::is_valid_key(&i.position)),
        "fixture is numeric"
    );

    db.migrate().await.unwrap();
    let converted = db;
    let items = converted.get_items_for_list(list_id).await.unwrap();
    let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, vec!["first", "second", "third"]);
    assert!(items.iter().all(|i| fractional::is_valid_key(&i.position)));
    assert!(fractional::is_valid_key(
        &converted.get_list(list_id).await.unwrap().unwrap().position
    ));
}

#[tokio::test]
async fn server_applies_an_update_only_when_it_is_newer_than_the_field() {
    let (_, state) = build_app().await;
    let db = &state.db;
    let list_id = Uuid::new_v4();
    db.apply_mutation(&Mutation::ListAdd(list(list_id)), 1, "d", 0)
        .await
        .unwrap();
    let milk = item(list_id, "Milk", "a0", 100);
    db.apply_mutation(&Mutation::ItemAdd(milk.clone()), 1, "d", 0)
        .await
        .unwrap();

    let rename = |title: &str, updated_at: i64| Mutation::ItemSet {
        id: milk.id,
        list_id,
        field: ItemField::Title(title.to_string()),
        updated_at,
    };
    db.apply_mutation(&rename("Oat milk", 300), 2, "fast-device", 0)
        .await
        .unwrap();
    let stale_seq = db
        .apply_mutation(&rename("Soy milk", 200), 3, "slow-device", 0)
        .await
        .unwrap();
    assert_eq!(
        stale_seq,
        Some(4),
        "the stale update is still logged so peers converge on it"
    );
    let tie_seq = db
        .apply_mutation(&rename("Tie", 300), 4, "other-device", 0)
        .await
        .unwrap();
    assert_eq!(tie_seq, Some(5));

    let row = db.get_item(milk.id).await.unwrap().unwrap();
    assert_eq!(row.title, "Oat milk", "older and equal timestamps must not overwrite");
    assert_eq!(row.updated_at, 300);

    db.apply_mutation(&rename("Almond milk", 301), 5, "d", 0).await.unwrap();
    assert_eq!(db.get_item(milk.id).await.unwrap().unwrap().title, "Almond milk");

    db.apply_mutation(
        &Mutation::ItemSet {
            id: milk.id,
            list_id,
            field: ItemField::Completed(true),
            updated_at: 100,
        },
        6,
        "slow-device",
        0,
    )
    .await
    .unwrap();
    assert!(
        !db.get_item(milk.id).await.unwrap().unwrap().completed,
        "stale completion ignored"
    );
    db.apply_mutation(
        &Mutation::ItemSet {
            id: milk.id,
            list_id,
            field: ItemField::Position("a1".to_string()),
            updated_at: 100,
        },
        7,
        "slow-device",
        0,
    )
    .await
    .unwrap();
    assert_eq!(
        db.get_item(milk.id).await.unwrap().unwrap().position,
        "a0",
        "stale move ignored"
    );

    db.apply_mutation(
        &Mutation::ListSet {
            id: list_id,
            field: ListField::Name("Renamed".to_string()),
            updated_at: 50,
        },
        8,
        "d",
        0,
    )
    .await
    .unwrap();
    db.apply_mutation(
        &Mutation::ListSet {
            id: list_id,
            field: ListField::Name("Stale".to_string()),
            updated_at: 20,
        },
        9,
        "d",
        0,
    )
    .await
    .unwrap();
    assert_eq!(db.get_list(list_id).await.unwrap().unwrap().name, "Renamed");

    let snapshot = db.snapshot(list_id).await.unwrap().unwrap().0;
    assert_eq!(
        snapshot.items[0].title, "Almond milk",
        "snapshots see the LWW-protected state"
    );
}

#[tokio::test]
async fn replaying_the_log_with_the_client_rule_matches_the_server_state() {
    let (_, state) = build_app().await;
    let db = &state.db;
    let list_id = Uuid::new_v4();
    db.apply_mutation(&Mutation::ListAdd(list(list_id)), 1, "d", 0)
        .await
        .unwrap();
    let a = item(list_id, "a", "a0", 10);
    let b = item(list_id, "b", "a1", 10);
    db.apply_mutation(&Mutation::ItemAdd(a.clone()), 1, "d", 0)
        .await
        .unwrap();
    db.apply_mutation(&Mutation::ItemAdd(b.clone()), 1, "d", 0)
        .await
        .unwrap();
    let ops = [
        Mutation::ItemSet {
            id: a.id,
            list_id,
            field: ItemField::Title("a3".into()),
            updated_at: 30,
        },
        Mutation::ItemSet {
            id: a.id,
            list_id,
            field: ItemField::Title("a1".into()),
            updated_at: 11,
        },
        Mutation::ItemSet {
            id: b.id,
            list_id,
            field: ItemField::Completed(true),
            updated_at: 40,
        },
        Mutation::ItemSet {
            id: b.id,
            list_id,
            field: ItemField::Completed(false),
            updated_at: 35,
        },
        Mutation::ItemSet {
            id: b.id,
            list_id,
            field: ItemField::Position("Zz".into()),
            updated_at: 50,
        },
        Mutation::ItemSet {
            id: b.id,
            list_id,
            field: ItemField::Position("a2".into()),
            updated_at: 45,
        },
        Mutation::ItemSet {
            id: a.id,
            list_id,
            field: ItemField::Title("a2".into()),
            updated_at: 20,
        },
    ];
    for (i, op) in ops.iter().enumerate() {
        db.apply_mutation(op, 100 + i as i64, "d", 0).await.unwrap();
    }

    let mut replayed: Vec<Item> = Vec::new();
    for (m, _) in db.mutations_after(list_id, 0).await.unwrap() {
        m.apply_to_items(&mut replayed);
    }
    let server = db.snapshot(list_id).await.unwrap().unwrap().0.items;
    assert_eq!(replayed, server);
    assert_eq!(
        server.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
        vec!["b", "a3"]
    );
    assert!(server[0].completed);
}

#[tokio::test]
async fn a_cursor_ahead_of_the_server_gets_a_reset_snapshot() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    let ahead = sync(&app, &token, vec![], Some(50)).await;
    assert!(ahead.reset);
    assert!(ahead.snapshot.is_some());
    assert_eq!(ahead.cursor, 1);
}

/// Runs the statement `restore-backup.sh` and `receive-release.sh` run on a copy that goes back into use.
async fn stamp_as_restored(state: &AppState, now_ms: i64) {
    for script in ["restore-backup.sh", "receive-release.sh"] {
        let path = format!("{}/../../deployment/{script}", env!("CARGO_MANIFEST_DIR"));
        let sql = "UPDATE lists SET compaction_floor = MAX(compaction_floor, $(date +%s%3N))";
        assert!(std::fs::read_to_string(path).unwrap().contains(sql), "{script}");
    }
    sqlx::query("UPDATE lists SET compaction_floor = MAX(compaction_floor, ?)")
        .bind(now_ms)
        .execute(state.db.pool())
        .await
        .unwrap();
}

/// The second restored copy is older than the first, so its log is behind what the device holds.
#[tokio::test]
async fn every_restore_resets_a_device_even_after_others_have_edited() {
    let list_id = Uuid::new_v4();
    let mut device = None;
    for (edits, now_ms) in [(10, 1_800_000_000_000), (5, 1_800_000_060_000)] {
        let (app, state) = build_app().await;
        create_list(&app, list_id).await;
        let token = write_token(&state, list_id).await;
        for n in 0..edits {
            sync(
                &app,
                &token,
                vec![Mutation::ItemAdd(item(list_id, &format!("Old {n}"), "a0", 1))],
                Some(0),
            )
            .await;
        }
        stamp_as_restored(&state, now_ms).await;
        for n in 0..20 {
            sync(
                &app,
                &token,
                vec![Mutation::ItemAdd(item(list_id, &format!("New {n}"), "a0", 1))],
                Some(0),
            )
            .await;
        }
        let answer = sync(&app, &token, vec![], device.or(Some(3))).await;
        assert!(answer.reset, "a cursor from before the restore must not be resumed");
        assert_eq!(answer.snapshot.unwrap().items.len(), edits + 20);
        assert!(!sync(&app, &token, vec![], Some(answer.cursor)).await.reset);
        device = Some(answer.cursor);
    }
}
