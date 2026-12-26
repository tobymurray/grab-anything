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
use serde_json::{Value, json};
use shared::{Item, ItemField, List, Mutation, Permission, fractional};
use tower::ServiceExt;
use uuid::Uuid;

const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

fn server(db: Database) -> (Router, AppState) {
    let state = AppState::new(db);
    let options = RouterOptions {
        rate_limits: RateLimits::disabled(),
        static_files_path: None,
    };
    (build_router(state.clone(), options), state)
}

fn list(id: Uuid) -> Mutation {
    Mutation::ListAdd(List {
        id,
        name: "L".into(),
        created_at: 1,
        updated_at: 1,
        position: fractional::first_key(),
        is_default: false,
    })
}

fn add(list_id: Uuid, title: &str) -> Mutation {
    Mutation::ItemAdd(Item {
        id: Uuid::new_v4(),
        list_id,
        title: title.into(),
        completed: false,
        position: "a0".into(),
        notes: String::new(),
        field_times: shared::FieldTimes::all(1),
        updated_at: 1,
    })
}

async fn token(state: &AppState, list_id: Uuid) -> String {
    create_token(state.db.pool(), list_id, Permission::Write, None, None)
        .await
        .unwrap()
        .token
}

#[derive(Default)]
struct Device {
    since: Value,
    titles: Vec<String>,
}

impl Device {
    async fn sync(&mut self, app: &Router, token: &str, mutations: Vec<Mutation>) -> Value {
        let body = json!({ "mutations": mutations, "since": self.since,
                           "device_id": "d", "protocol": shared::PROTOCOL_VERSION });
        let request = Request::post("/api/sync")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(request).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let r: Value = serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        if let Some(items) = r["snapshot"]["items"].as_array() {
            self.titles = items.iter().map(|i| i["title"].as_str().unwrap().into()).collect();
        }
        for m in serde_json::from_value::<Vec<Mutation>>(r["mutations"].clone()).unwrap() {
            if let Mutation::ItemAdd(i) = m
                && !self.titles.contains(&i.title)
            {
                self.titles.push(i.title);
            }
        }
        self.titles.sort();
        self.since = r["cursor"].clone();
        r
    }
}

#[tokio::test]
async fn edits_after_retention_empties_the_log_reach_a_current_device() {
    let db = Database::new(":memory:").await.unwrap();
    let id = Uuid::new_v4();
    let (app, state) = server(db);
    let t = token(&state, id).await;
    state.db.apply_mutation(&list(id), 1, "d", 0).await.unwrap();
    state.db.apply_mutation(&add(id, "milk"), 1, "d", 0).await.unwrap();
    let mut device = Device::default();
    device.sync(&app, &t, vec![]).await;
    assert_eq!(device.since, 2);

    state
        .db
        .compact(RETENTION_MS + 1000, COMPACT_AFTER_MS, RETENTION_MS)
        .await
        .unwrap();
    let seq = state
        .db
        .apply_mutation(&add(id, "eggs"), RETENTION_MS + 1000, "peer", 0)
        .await
        .unwrap();
    device.sync(&app, &t, vec![]).await;
    assert_eq!(device.titles, ["eggs", "milk"], "eggs was logged as seq {seq:?}");

    let quiet = device.sync(&app, &t, vec![]).await;
    assert!(
        quiet["snapshot"].is_null(),
        "an up-to-date device is not reset every round"
    );
}

#[tokio::test]
async fn edits_after_compaction_drops_the_newest_row_reach_a_current_device() {
    let db = Database::new(":memory:").await.unwrap();
    let id = Uuid::new_v4();
    let (app, state) = server(db);
    let t = token(&state, id).await;
    let gone = add(id, "gone");
    let late = Mutation::ItemSet {
        id: gone.target_id(),
        list_id: id,
        field: ItemField::Completed(true),
        updated_at: 9,
    };
    let delete = Mutation::ItemDelete {
        id: gone.target_id(),
        list_id: id,
    };
    for m in [list(id), gone, delete] {
        state.db.apply_mutation(&m, 1, "d", 0).await.unwrap();
    }
    // Applying it would be refused, but an older database can hold one.
    state.db.log_unified_mutation(&late, 1, "d", 0).await.unwrap();
    let mut device = Device::default();
    device.sync(&app, &t, vec![]).await;
    assert_eq!(device.since, 4);
    state
        .db
        .compact(COMPACT_AFTER_MS + 1000, COMPACT_AFTER_MS, RETENTION_MS)
        .await
        .unwrap();
    let seq = state
        .db
        .apply_mutation(&add(id, "eggs"), COMPACT_AFTER_MS + 1000, "peer", 0)
        .await
        .unwrap();
    device.sync(&app, &t, vec![]).await;
    assert_eq!(device.titles, ["eggs"], "eggs was logged as seq {seq:?}");
}

/// The newest row can be the losing one: an edit made offline earlier but sent later.
#[tokio::test]
async fn edits_after_compaction_drops_a_losing_newest_row_reach_a_current_device() {
    let db = Database::new(":memory:").await.unwrap();
    let list_id = Uuid::new_v4();
    let milk = Item::new_with_timestamp(list_id, "Milk", "a0", 100);
    let id = milk.id;
    let title = |title: &str, updated_at| Mutation::ItemSet {
        id,
        list_id,
        field: ItemField::Title(title.into()),
        updated_at,
    };
    for m in [
        list(list_id),
        Mutation::ItemAdd(milk),
        title("Oat milk", 300),
        title("Late", 200),
    ] {
        db.apply_mutation(&m, 1, "d", 0).await.unwrap();
    }
    let cursor = db.list_cursor(list_id).await.unwrap();
    db.compact(COMPACT_AFTER_MS + 2, COMPACT_AFTER_MS, 0).await.unwrap();

    let tick = Mutation::ItemSet {
        id,
        list_id,
        field: ItemField::Completed(true),
        updated_at: 400,
    };
    db.apply_mutation(&tick, COMPACT_AFTER_MS + 3, "peer", 0).await.unwrap();
    let missed = db.mutations_after(list_id, cursor).await.unwrap();
    assert_eq!(missed.into_iter().map(|(m, _)| m).collect::<Vec<_>>(), [tick]);
}
