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
    let body =
        serde_json::json!({ "id": id, "name": "Groceries", "position": fractional::first_key(), "is_default": false });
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
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::AUTHORIZATION, format!("Bearer {reader}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"mutations":[],"since":null}"#))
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
