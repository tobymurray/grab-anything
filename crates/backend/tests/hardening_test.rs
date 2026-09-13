use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::{create_bootstrap_token_if_none, create_token},
    db::Database,
    rate_limit::{RateLimiter, RateLimits},
    router::{DEFAULT_BODY_LIMIT, RouterOptions, build_router},
    state::AppState,
};
use shared::Permission;
use tower::ServiceExt;
use uuid::Uuid;

// ─── helpers ────────────────────────────────────────────────────────────────

async fn build_app(auth_required: bool, rate_limits: RateLimits) -> (Router, AppState) {
    let db = Database::new(":memory:").await.expect("in-memory DB");
    let mut state = AppState::new(db);
    state.auth_required = auth_required;
    let app = build_router(
        state.clone(),
        RouterOptions {
            rate_limits,
            static_files_path: None,
        },
    );
    (app, state)
}

fn unauth_limit(per_minute: u32, trust_proxy_headers: bool) -> RateLimits {
    RateLimits {
        general: RateLimiter::per_minute(0),
        unauthenticated: RateLimiter::per_minute(per_minute),
        trust_proxy_headers,
    }
}

fn json_req(method: &str, uri: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

fn bearer(mut req: Request<Body>, token: &str) -> Request<Body> {
    req.headers_mut()
        .insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    req
}

fn get_req(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn list_body(id: Uuid) -> serde_json::Value {
    serde_json::json!({ "id": id, "name": "Test", "position": 1.0, "is_default": false })
}

fn list_body_forwarded_from(ip: &str) -> Request<Body> {
    let mut req = json_req("POST", "/api/lists", list_body(Uuid::new_v4()));
    req.headers_mut().insert("x-forwarded-for", ip.parse().unwrap());
    req
}

fn item_add(list_id: Uuid, title: &str) -> serde_json::Value {
    serde_json::json!({ "ItemAdd": {
        "id": Uuid::new_v4(), "list_id": list_id, "title": title, "completed": false, "position": 1.0, "updated_at": 1
    }})
}

fn sync_body(mutations: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({ "mutations": mutations, "last_sync_timestamp": null })
}

fn bootstrap_token_req(list_id: Uuid) -> Request<Body> {
    json_req(
        "POST",
        &format!("/api/lists/{list_id}/tokens"),
        serde_json::json!({ "permission": "write" }),
    )
}

async fn create_list(app: &Router, id: Uuid) {
    let resp = app
        .clone()
        .oneshot(json_req("POST", "/api/lists", list_body(id)))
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

async fn body_string(resp: axum::response::Response) -> String {
    String::from_utf8(to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap()
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    serde_json::from_str(&body_string(resp).await).unwrap()
}

// ─── rate limiting ──────────────────────────────────────────────────────────

#[tokio::test]
async fn unauthenticated_list_creation_is_rate_limited() {
    let (app, _) = build_app(true, unauth_limit(2, false)).await;

    for _ in 0..2 {
        let resp = app
            .clone()
            .oneshot(json_req("POST", "/api/lists", list_body(Uuid::new_v4())))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    let resp = app
        .clone()
        .oneshot(json_req("POST", "/api/lists", list_body(Uuid::new_v4())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(resp.headers().contains_key("retry-after"), "429 must carry Retry-After");
}

#[tokio::test]
async fn bootstrap_token_minting_shares_the_unauthenticated_bucket() {
    let (app, _) = build_app(true, unauth_limit(1, false)).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;

    let resp = app.clone().oneshot(bootstrap_token_req(list_id)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn authenticated_routes_use_the_general_limiter_not_the_unauth_one() {
    let (app, state) = build_app(true, unauth_limit(1, false)).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    for _ in 0..5 {
        let resp = app
            .clone()
            .oneshot(bearer(get_req("/api/lists"), &token))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "general limiter is disabled, must pass");
    }
}

#[tokio::test]
async fn forwarded_for_gives_each_client_its_own_bucket_when_trusted() {
    let (app, _) = build_app(true, unauth_limit(1, true)).await;
    for ip in ["203.0.113.1", "203.0.113.2"] {
        let resp = app.clone().oneshot(list_body_forwarded_from(ip)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "client {ip} has its own bucket");
    }
}

#[tokio::test]
async fn forwarded_for_is_ignored_when_untrusted() {
    let (app, _) = build_app(true, unauth_limit(1, false)).await;
    let mut statuses = Vec::new();
    for ip in ["203.0.113.1", "203.0.113.2"] {
        statuses.push(
            app.clone()
                .oneshot(list_body_forwarded_from(ip))
                .await
                .unwrap()
                .status(),
        );
    }
    assert_eq!(statuses, vec![StatusCode::OK, StatusCode::TOO_MANY_REQUESTS]);
}

// ─── body limits ────────────────────────────────────────────────────────────

#[tokio::test]
async fn oversized_list_body_is_rejected() {
    let (app, _) = build_app(true, RateLimits::disabled()).await;
    let huge_name = "x".repeat(DEFAULT_BODY_LIMIT + 4 * 1024);
    let resp = app
        .oneshot(json_req(
            "POST",
            "/api/lists",
            serde_json::json!({ "id": Uuid::new_v4(), "name": huge_name, "position": 1.0, "is_default": false }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn sync_accepts_a_body_larger_than_the_default_limit() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    let item_id = Uuid::new_v4();
    let mut mutations = vec![serde_json::json!({ "ItemAdd": {
        "id": item_id, "list_id": list_id, "title": "Milk", "completed": false, "position": 1.0, "updated_at": 1
    }})];
    for i in 0..400 {
        mutations.push(serde_json::json!({ "ItemSetComplete": {
            "id": item_id, "list_id": list_id, "completed": i % 2 == 0, "updated_at": 2 + i
        }}));
    }
    let body = serde_json::json!({ "mutations": mutations, "last_sync_timestamp": null, "device_id": "d" });
    assert!(serde_json::to_vec(&body).unwrap().len() > DEFAULT_BODY_LIMIT);

    let resp = app
        .oneshot(bearer(json_req("POST", "/api/sync", body), &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

// ─── input validation ───────────────────────────────────────────────────────

#[tokio::test]
async fn over_long_list_name_is_a_400_not_a_row() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let id = Uuid::new_v4();
    let resp = app
        .clone()
        .oneshot(json_req(
            "POST",
            "/api/lists",
            serde_json::json!({ "id": id, "name": "x".repeat(shared::MAX_TEXT_LEN + 1), "position": 1.0, "is_default": false }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(state.db.get_list(id).await.unwrap().is_none());
}

#[tokio::test]
async fn sync_rejects_out_of_range_position_literal() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    let raw = format!(
        r#"{{"mutations":[{{"ItemAdd":{{"id":"{}","list_id":"{}","title":"Milk","completed":false,"position":1e999,"updated_at":1}}}}],"last_sync_timestamp":null}}"#,
        Uuid::new_v4(),
        list_id
    );
    let req = Request::builder()
        .method("POST")
        .uri("/api/sync")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(raw))
        .unwrap();
    let resp = app.oneshot(bearer(req, &token)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.db.get_items_for_list(list_id).await.unwrap().len(), 0);
}

#[tokio::test]
async fn sync_rejects_over_long_title() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    let body = sync_body(vec![item_add(list_id, &"x".repeat(shared::MAX_TEXT_LEN + 1))]);
    let resp = app
        .oneshot(bearer(json_req("POST", "/api/sync", body), &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.db.get_items_for_list(list_id).await.unwrap().len(), 0);
}

// ─── auth bypass ────────────────────────────────────────────────────────────

#[tokio::test]
async fn bypass_mode_sync_and_reads_work_without_tokens() {
    let (app, state) = build_app(false, RateLimits::disabled()).await;
    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();
    create_list(&app, list_a).await;
    create_list(&app, list_b).await;

    let resp = app
        .clone()
        .oneshot(json_req(
            "POST",
            "/api/sync",
            sync_body(vec![item_add(list_a, "A"), item_add(list_b, "B")]),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "bypass mode must accept mutations for any list"
    );
    let body = body_json(resp).await;
    assert_eq!(
        body["mutations"].as_array().unwrap().len(),
        2,
        "returns every list's mutations"
    );

    assert_eq!(state.db.get_items_for_list(list_a).await.unwrap().len(), 1);
    assert_eq!(state.db.get_items_for_list(list_b).await.unwrap().len(), 1);

    let resp = app.clone().oneshot(get_req("/api/lists")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.as_array().unwrap().len(), 2);

    let resp = app.oneshot(get_req("/api/items")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.as_array().unwrap().len(), 2);
}

// ─── bootstrap minting ──────────────────────────────────────────────────────

#[tokio::test]
async fn bootstrap_mint_is_atomic_and_one_shot() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;

    let mut handles = Vec::new();
    for _ in 0..10 {
        let pool = state.db.pool().clone();
        handles.push(tokio::spawn(async move {
            create_bootstrap_token_if_none(&pool, list_id, Permission::Write, None, None)
                .await
                .unwrap()
        }));
    }
    let mut winners = 0;
    for h in handles {
        if h.await.unwrap().is_some() {
            winners += 1;
        }
    }
    assert_eq!(winners, 1, "exactly one concurrent bootstrap mint may succeed");

    let resp = app.oneshot(bootstrap_token_req(list_id)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

// ─── token management auth ──────────────────────────────────────────────────

#[tokio::test]
async fn token_management_accepts_authorization_header() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    let req = json_req(
        "POST",
        &format!("/api/lists/{list_id}/tokens/authorized"),
        serde_json::json!({ "permission": "read", "expires_at": null, "device_id": null }),
    );
    let resp = app.clone().oneshot(bearer(req, &token)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let minted = body_json(resp).await;
    let share = minted["token"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(bearer(get_req("/api/tokens/info"), &share))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let revoke = Request::builder()
        .method("DELETE")
        .uri("/api/tokens/revoke")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(bearer(revoke, &token)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn token_info_without_any_token_is_forbidden() {
    let (app, _) = build_app(true, RateLimits::disabled()).await;
    let resp = app.oneshot(get_req("/api/tokens/info")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
