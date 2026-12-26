use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::{create_token, revoke_token},
    db::Database,
    rate_limit::RateLimits,
    router::{RouterOptions, build_router},
    state::AppState,
};
use shared::{Mutation, Permission, fractional};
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

async fn get_items(app: &Router, token: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/items")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

#[tokio::test]
async fn a_deleted_list_answers_gone_not_forbidden() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let owner = create_token(state.db.pool(), list_id, Permission::Write, None, None)
        .await
        .unwrap()
        .token;
    let sharee = create_token(state.db.pool(), list_id, Permission::Read, None, None)
        .await
        .unwrap()
        .token;

    let body = serde_json::json!({ "mutations": [Mutation::ListDelete(list_id)], "since": 1, "device_id": "owner" });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::AUTHORIZATION, format!("Bearer {owner}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    for token in [&owner, &sharee] {
        let (status, body) = get_items(&app, token).await;
        assert_eq!(status, StatusCode::GONE, "{body}");
        assert_eq!(body["errcode"], "LIST_DELETED");
    }
}

#[tokio::test]
async fn revoked_unknown_and_read_only_tokens_have_distinct_errcodes() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;

    let revoked = create_token(state.db.pool(), list_id, Permission::Write, None, None)
        .await
        .unwrap()
        .token;
    revoke_token(state.db.pool(), &revoked).await.unwrap();
    let (status, body) = get_items(&app, &revoked).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errcode"], "TOKEN_REVOKED");

    let (status, body) = get_items(&app, "not-a-token").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errcode"], "TOKEN_UNKNOWN");

    let expired = create_token(state.db.pool(), list_id, Permission::Write, Some(1), None)
        .await
        .unwrap()
        .token;
    let (status, body) = get_items(&app, &expired).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errcode"], "TOKEN_EXPIRED");

    let reader = create_token(state.db.pool(), list_id, Permission::Read, None, None)
        .await
        .unwrap()
        .token;
    let push = serde_json::json!({ "mutations": [{ "ListDelete": list_id }], "since": null });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::AUTHORIZATION, format!("Bearer {reader}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(push.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["errcode"], "INSUFFICIENT_PERMISSION");
}

#[tokio::test]
async fn legacy_databases_lose_the_token_cascade_on_migration() {
    let path = std::env::temp_dir().join(format!("grab-anything-legacy-{}.db", Uuid::new_v4()));
    let url = format!("sqlite:{}?mode=rwc", path.display());
    {
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        sqlx::query("CREATE TABLE lists (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, position TEXT NOT NULL, is_default INTEGER NOT NULL DEFAULT 0)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE share_tokens (id INTEGER PRIMARY KEY AUTOINCREMENT, token_hash TEXT NOT NULL UNIQUE, list_id TEXT NOT NULL, permission TEXT NOT NULL CHECK(permission IN ('read', 'write')), created_at INTEGER NOT NULL, expires_at INTEGER, revoked_at INTEGER, created_by_device_id TEXT, FOREIGN KEY (list_id) REFERENCES lists(id) ON DELETE CASCADE)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    let db = Database::new(&url).await.unwrap();
    let fks = sqlx::query("PRAGMA foreign_key_list(share_tokens)")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert!(fks.is_empty(), "share_tokens must no longer reference lists");

    let list_id = Uuid::new_v4();
    let list = shared::List {
        id: list_id,
        ..shared::List::new("L", fractional::first_key(), false)
    };
    db.apply_mutation(&Mutation::ListAdd(list), 1, "d", 0).await.unwrap();
    let token = create_token(db.pool(), list_id, Permission::Write, None, None)
        .await
        .unwrap()
        .token;
    db.apply_mutation(&Mutation::ListDelete(list_id), 2, "d", 0)
        .await
        .unwrap();
    let verdict = backend::capability::verify_token(db.pool(), &token).await;
    assert!(
        matches!(verdict, Err(backend::capability::AuthError::ListDeleted)),
        "{verdict:?}"
    );

    let _ = std::fs::remove_file(&path);
}

async fn request(app: &Router, method: &str, uri: &str, token: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn a_write_token_can_list_and_revoke_the_lists_other_tokens() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let owner = create_token(state.db.pool(), list_id, Permission::Write, None, Some("phone".into()))
        .await
        .unwrap()
        .token;
    let shared_with_friend = create_token(state.db.pool(), list_id, Permission::Read, None, None)
        .await
        .unwrap()
        .token;

    let (status, body) = request(&app, "GET", &format!("/api/lists/{list_id}/tokens"), &owner).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().unwrap();
    assert_eq!(rows.len(), 3, "the token it was created with, phone and friend: {body}");
    assert!(
        rows.iter()
            .all(|r| r.get("token").is_none() && r.get("token_hash").is_none()),
        "{body}"
    );
    let current: Vec<&serde_json::Value> = rows.iter().filter(|r| r["is_current"] == true).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["permission"], "write");
    assert_eq!(current[0]["created_by_device_id"], "phone");
    let friend_row = rows.iter().find(|r| r["permission"] == "read").unwrap();
    let friend_id = friend_row["id"].as_i64().unwrap();

    let (status, _) = request(
        &app,
        "GET",
        &format!("/api/lists/{list_id}/tokens"),
        &shared_with_friend,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a read token cannot enumerate tokens");

    let (status, _) = request(
        &app,
        "DELETE",
        &format!("/api/lists/{list_id}/tokens/{friend_id}"),
        &owner,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = get_items(&app, &shared_with_friend).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errcode"], "TOKEN_REVOKED");

    let (status, _) = request(
        &app,
        "DELETE",
        &format!("/api/lists/{list_id}/tokens/{friend_id}"),
        &owner,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "revoking twice is idempotent");
    let (status, body) = request(&app, "DELETE", &format!("/api/lists/{list_id}/tokens/999999"), &owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (_, body) = request(&app, "GET", &format!("/api/lists/{list_id}/tokens"), &owner).await;
    let revoked_row = body.as_array().unwrap().iter().find(|r| r["id"] == friend_id).unwrap();
    assert!(revoked_row["revoked_at"].is_i64());
}

#[tokio::test]
async fn tokens_of_another_list_cannot_be_listed_or_revoked() {
    let (app, state) = build_app().await;
    let mine = Uuid::new_v4();
    let theirs = Uuid::new_v4();
    create_list(&app, mine).await;
    create_list(&app, theirs).await;
    let my_token = create_token(state.db.pool(), mine, Permission::Write, None, None)
        .await
        .unwrap()
        .token;
    let their_token = create_token(state.db.pool(), theirs, Permission::Write, None, None)
        .await
        .unwrap()
        .token;
    let (_, rows) = request(&app, "GET", &format!("/api/lists/{theirs}/tokens"), &their_token).await;
    let their_id = rows.as_array().unwrap()[0]["id"].as_i64().unwrap();

    let (status, body) = request(&app, "GET", &format!("/api/lists/{theirs}/tokens"), &my_token).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errcode"], "INSUFFICIENT_PERMISSION");
    let (status, _) = request(
        &app,
        "DELETE",
        &format!("/api/lists/{theirs}/tokens/{their_id}"),
        &my_token,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = request(
        &app,
        "DELETE",
        &format!("/api/lists/{mine}/tokens/{their_id}"),
        &my_token,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a foreign token id under my list is simply not found"
    );
    let (status, _) = get_items(&app, &their_token).await;
    assert_eq!(status, StatusCode::OK, "their token is untouched");
}

#[tokio::test]
async fn share_tokens_can_carry_an_expiry_but_not_one_in_the_past() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let owner = create_token(state.db.pool(), list_id, Permission::Write, None, None)
        .await
        .unwrap()
        .token;
    let now = chrono::Utc::now().timestamp_millis();

    let mint = |expires_at: serde_json::Value| {
        let owner = owner.clone();
        let app = app.clone();
        async move {
            let body = serde_json::json!({ "permission": "read", "expires_at": expires_at });
            let resp = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/lists/{list_id}/tokens/authorized"))
                        .header(header::AUTHORIZATION, format!("Bearer {owner}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(serde_json::to_vec(&body).unwrap()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
            (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
        }
    };

    let (status, body) = mint(serde_json::json!(now - 1_000)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["errcode"], "BAD_REQUEST");

    let in_an_hour = now + 60 * 60 * 1_000;
    let (status, body) = mint(serde_json::json!(in_an_hour)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["expires_at"], in_an_hour);
    let (status, _) = get_items(&app, body["token"].as_str().unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    let (_, rows) = request(&app, "GET", &format!("/api/lists/{list_id}/tokens"), &owner).await;
    assert!(rows.as_array().unwrap().iter().any(|r| r["expires_at"] == in_an_hour));
}
