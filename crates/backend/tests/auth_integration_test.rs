/// Integration tests for Phase 6.2: token enforcement on HTTP data endpoints.
///
/// Each test builds a minimal in-memory app (no CORS/tracing middleware) and
/// sends requests through the full Axum routing stack using `tower::ServiceExt`.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    routing::{get, post},
};
use backend::{capability::create_token, db::Database, handlers, state::AppState};
use shared::Permission;
use tower::ServiceExt;
use uuid::Uuid;

// ─── helpers ────────────────────────────────────────────────────────────────

async fn build_test_app() -> (Router, AppState) {
    let db = Database::new(":memory:").await.expect("in-memory DB");
    let state = AppState::new(db);

    let app = Router::new()
        .route("/api/items", get(handlers::get_items).post(handlers::create_item))
        .route(
            "/api/items/{id}",
            post(handlers::update_item).delete(handlers::delete_item),
        )
        .route("/api/lists", get(handlers::get_lists).post(handlers::create_list))
        .route("/api/sync", post(handlers::sync_mutations))
        .with_state(state.clone());

    (app, state)
}

/// Returns the list's write token.
async fn create_list(app: Router, list_id: Uuid) -> String {
    let token = Uuid::new_v4().simple().to_string();
    let body = serde_json::json!({
        "list_id": list_id,
        "name": "Test List",
        "position": "a0",
        "is_default": false,
        "token": token
    });

    let resp = app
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

    assert_eq!(resp.status(), StatusCode::OK, "create_list helper failed");
    token
}

// ─── 403 without token ───────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_items_no_token_returns_403() {
    let (app, _state) = build_test_app().await;

    let resp = app
        .oneshot(Request::builder().uri("/api/items").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_get_lists_no_token_returns_403() {
    let (app, _state) = build_test_app().await;

    let resp = app
        .oneshot(Request::builder().uri("/api/lists").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_post_items_no_token_returns_403() {
    let (app, _state) = build_test_app().await;

    let body = serde_json::json!({ "title": "Buy milk" });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/items")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_sync_no_token_returns_403() {
    let (app, _state) = build_test_app().await;

    let body = serde_json::json!({
        "mutations": [],
        "since": null,
        "device_id": null
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ─── 200 with valid token (Authorization: Bearer) ───────────────────────────

#[tokio::test]
async fn test_get_lists_bearer_token_returns_200_and_filters_to_one_list() {
    let (app, _state) = build_test_app().await;
    let list_id = Uuid::new_v4();

    let token = create_list(app.clone(), list_id).await;

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/lists")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);

    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let lists: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let arr = lists.as_array().unwrap();

    // Exactly one list returned — the one the token grants access to.
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"].as_str().unwrap(), list_id.to_string().as_str());
}

// ─── a valid token in ?token= is ignored ─────────────────────────────────────

#[tokio::test]
async fn test_get_lists_query_param_token_is_rejected() {
    let (app, _state) = build_test_app().await;
    let list_id = Uuid::new_v4();

    let token = create_list(app.clone(), list_id).await;

    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/lists?token={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ─── 403 with wrong-list token ───────────────────────────────────────────────

#[tokio::test]
async fn test_get_lists_wrong_list_token_returns_correct_list_only() {
    let (app, _state) = build_test_app().await;
    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();

    // Create two independent lists and a token for each.
    let token_a = create_list(app.clone(), list_a).await;

    let token_b = create_list(app.clone(), list_b).await;

    // Token A should only see list A.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/lists")
                .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let lists: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(lists.as_array().unwrap().len(), 1);
    assert_eq!(lists[0]["id"].as_str().unwrap(), list_a.to_string().as_str());

    // Token B should only see list B.
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/lists")
                .header(header::AUTHORIZATION, format!("Bearer {token_b}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let lists: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(lists.as_array().unwrap().len(), 1);
    assert_eq!(lists[0]["id"].as_str().unwrap(), list_b.to_string().as_str());
}

// ─── read-only token cannot write ────────────────────────────────────────────

#[tokio::test]
async fn test_read_only_token_cannot_create_item() {
    let (app, state) = build_test_app().await;
    let list_id = Uuid::new_v4();

    create_list(app.clone(), list_id).await;

    let read_token = create_token(state.db.pool(), list_id, Permission::Read, None, None)
        .await
        .unwrap();

    let body = serde_json::json!({ "title": "Should be rejected" });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/items")
                .header(header::AUTHORIZATION, format!("Bearer {}", read_token.token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ─── item ownership check ────────────────────────────────────────────────────

#[tokio::test]
async fn test_delete_item_in_other_list_returns_403() {
    let (app, state) = build_test_app().await;
    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();

    let token_a = create_list(app.clone(), list_a).await;

    let token_b = create_list(app.clone(), list_b).await;

    // Create an item in list_b directly via token_b.
    let body = serde_json::json!({ "title": "item in list B" });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/items")
                .header(header::AUTHORIZATION, format!("Bearer {token_b}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let item: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let item_id = item["id"].as_str().unwrap().to_string();

    // Token_a trying to delete an item in list_b → 403.
    // (We use the pool directly to give token_a write permission for its own list.)
    let _ = create_token(state.db.pool(), list_a, Permission::Write, None, None)
        .await
        .unwrap();

    let resp = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/items/{item_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ─── sync mutation filtering ─────────────────────────────────────────────────

#[tokio::test]
async fn test_sync_rejects_mutation_for_wrong_list() {
    let (app, _state) = build_test_app().await;
    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();

    let token_a = create_list(app.clone(), list_a).await;

    // list_b is not created on the server — a rogue client pretends it exists.
    let mutation = shared::Mutation::ListAdd(shared::List {
        id: list_b,
        name: "Rogue list".to_string(),
        created_at: 1000,
        updated_at: 1000,
        position: "a0".to_string(),
        is_default: false,
    });

    let body = serde_json::json!({
        "mutations": [mutation],
        "since": null,
        "device_id": "test"
    });

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_sync_returns_only_mutations_for_token_list() {
    let (app, _state) = build_test_app().await;
    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();

    // Seed both lists.
    let token_a = create_list(app.clone(), list_a).await;

    let token_b = create_list(app.clone(), list_b).await;

    // Sync an item into list_b via token_b.
    let item_b = shared::Item {
        id: Uuid::new_v4(),
        list_id: list_b,
        title: "B item".to_string(),
        completed: false,
        position: "a0".to_string(),
        notes: String::new(),
        updated_at: 2000,
        field_times: shared::FieldTimes::all(2000),
    };
    let b_mutation = shared::Mutation::ItemAdd(item_b);
    let body_b = serde_json::json!({
        "mutations": [b_mutation],
        "since": 0,
        "device_id": "device-b"
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::AUTHORIZATION, format!("Bearer {token_b}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body_b).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Now sync token_a from timestamp 0 with no incoming mutations.
    // The response should contain mutations for list_a only — not the list_b item.
    let body_a = serde_json::json!({
        "mutations": [],
        "since": 0,
        "device_id": "device-a"
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::AUTHORIZATION, format!("Bearer {token_a}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body_a).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let sync_resp: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let returned_mutations = sync_resp["mutations"].as_array().unwrap();

    // None of the returned mutations should reference list_b.
    for m in returned_mutations {
        // Deserialize and check no ItemAdd refers to list_b.
        let m_str = serde_json::to_string(m).unwrap();
        assert!(
            !m_str.contains(&list_b.to_string()),
            "Sync for token_a leaked a mutation from list_b: {m_str}"
        );
    }
}

#[tokio::test]
async fn test_sync_rejects_changes_to_an_item_in_another_list() {
    let (app, state) = build_test_app().await;
    let (own, other) = (Uuid::new_v4(), Uuid::new_v4());
    let token = create_list(app.clone(), own).await;
    create_list(app.clone(), other).await;

    let item = shared::Item {
        id: Uuid::new_v4(),
        list_id: other,
        title: "milk".into(),
        completed: false,
        position: "a0".into(),
        notes: String::new(),
        field_times: shared::FieldTimes::all(1),
        updated_at: 1,
    };
    let add = shared::Mutation::ItemAdd(item.clone());
    state.db.apply_mutation(&add, 1, "owner", 0).await.unwrap();

    let id = item.id;
    let attempts = [
        shared::Mutation::ItemSet {
            id,
            list_id: own,
            field: shared::ItemField::Title("changed".into()),
            updated_at: 2,
        },
        shared::Mutation::ItemSet {
            id,
            list_id: own,
            field: shared::ItemField::Completed(true),
            updated_at: 2,
        },
        shared::Mutation::ItemSet {
            id,
            list_id: own,
            field: shared::ItemField::Position("a1".into()),
            updated_at: 2,
        },
        shared::Mutation::ItemDelete { id, list_id: own },
    ];
    let mut broadcasts = state.subscribe_mutations();
    for mutation in attempts {
        let kind = mutation.mutation_type();
        let body = serde_json::json!({ "mutations": [mutation], "since": 0, "device_id": "d" });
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
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{kind}");

        let row = state.db.get_item(id).await.unwrap().expect(kind);
        assert_eq!(
            (row.title.as_str(), row.completed, row.position.as_str(), row.updated_at),
            ("milk", false, "a0", 1),
            "{kind}"
        );
    }
    assert!(broadcasts.try_recv().is_err(), "a rejected change reaches no device");
}

/// Ids are chosen by clients, so an item can carry a list's id and a list an item's.
#[tokio::test]
async fn an_id_shared_by_a_list_and_an_item_gives_no_hold_over_either() {
    let (app, state) = build_test_app().await;
    let (mine, theirs, shared_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let my_token = create_list(app.clone(), mine).await;
    let their_token = create_list(app.clone(), theirs).await;
    let sync = async |token: &str, mutations: Vec<shared::Mutation>| {
        let body = serde_json::json!({ "mutations": mutations, "since": 0, "device_id": "d" });
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/sync")
                    .header("Authorization", format!("Bearer {token}"))
                    .header("Content-Type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    };
    let item = |id, list_id| shared::Item {
        id,
        list_id,
        title: "milk".into(),
        completed: false,
        position: "a0".into(),
        notes: String::new(),
        field_times: shared::FieldTimes::all(1),
        updated_at: 1,
    };

    let named_after_their_list = shared::Mutation::ItemAdd(item(theirs, mine));
    assert_eq!(sync(&my_token, vec![named_after_their_list]).await, StatusCode::OK);
    let rename = shared::Mutation::ListSet {
        id: theirs,
        field: shared::ListField::Name("Renamed".into()),
        updated_at: i64::MAX / 2,
    };
    assert_eq!(sync(&their_token, vec![rename]).await, StatusCode::OK);

    let their_item = shared::Mutation::ItemAdd(item(shared_id, theirs));
    assert_eq!(sync(&their_token, vec![their_item]).await, StatusCode::OK);
    let token = create_list(app.clone(), shared_id).await;
    let delete = shared::Mutation::ItemDelete {
        id: shared_id,
        list_id: shared_id,
    };
    assert_ne!(sync(&token, vec![delete]).await, StatusCode::OK);
    assert!(state.db.get_item(shared_id).await.unwrap().is_some());
}
