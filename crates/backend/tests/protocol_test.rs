use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::create_token,
    db::Database,
    rate_limit::RateLimits,
    router::{RouterOptions, build_router},
    state::AppState,
};
use shared::{PROTOCOL_VERSION, Permission, fractional};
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

async fn json(resp: axum::response::Response) -> (StatusCode, serde_json::Value) {
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn versions_endpoint_reports_the_protocol_without_a_token() {
    let (app, _) = build_app().await;
    let resp = app
        .oneshot(Request::builder().uri("/api/versions").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (status, body) = json(resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["protocol"], PROTOCOL_VERSION);
    assert!(body["server"].as_str().is_some_and(|v| !v.is_empty()));
}

#[tokio::test]
async fn sync_echoes_the_protocol_and_rejects_a_newer_client() {
    let (app, state) = build_app().await;
    let list_id = Uuid::new_v4();
    let body = serde_json::json!({ "list_id": list_id, "name": "L", "position": fractional::first_key(), "is_default": false, "token": Uuid::new_v4().simple().to_string() });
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
    let token = create_token(state.db.pool(), list_id, Permission::Write, None, None)
        .await
        .unwrap()
        .token;

    let sync = |payload: serde_json::Value| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let resp = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/sync")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                        .unwrap(),
                )
                .await
                .unwrap();
            json(resp).await
        }
    };

    let (status, body) =
        sync(serde_json::json!({ "mutations": [], "since": null, "protocol": PROTOCOL_VERSION })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["protocol"], PROTOCOL_VERSION);

    let (status, body) = sync(serde_json::json!({ "mutations": [], "since": null })).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a client that predates versioning is served: {body}"
    );

    let (status, body) =
        sync(serde_json::json!({ "mutations": [], "since": null, "protocol": PROTOCOL_VERSION + 1 })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["errcode"], "PROTOCOL_UNSUPPORTED");
}
