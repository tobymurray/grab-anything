//! Integration tests for the W1 hardening: rate limits, body limits, input
//! validation, the `BOOTSTRAP_AUTH=off` bypass path, and header-based tokens on
//! the token-management endpoints. These go through `router::build_router`, so
//! they exercise the same route table and middleware as production.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::create_token,
    db::Database,
    rate_limit::{RateLimiter, RateLimits},
    router::{RouterOptions, build_router},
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

fn json_req(method: &str, uri: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

fn list_body(id: Uuid) -> serde_json::Value {
    serde_json::json!({ "id": id, "name": "Test", "position": 1.0, "is_default": false })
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

// ─── rate limiting ──────────────────────────────────────────────────────────

#[tokio::test]
async fn unauthenticated_list_creation_is_rate_limited() {
    let limits = RateLimits {
        general: RateLimiter::per_minute(0),
        unauthenticated: RateLimiter::per_minute(2),
        trust_proxy_headers: false,
    };
    let (app, _) = build_app(true, limits).await;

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
    let limits = RateLimits {
        general: RateLimiter::per_minute(0),
        unauthenticated: RateLimiter::per_minute(1),
        trust_proxy_headers: false,
    };
    let (app, _) = build_app(true, limits).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await; // uses the single allowed request

    let resp = app
        .clone()
        .oneshot(json_req(
            "POST",
            &format!("/api/lists/{list_id}/tokens"),
            serde_json::json!({ "permission": "write" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn authenticated_routes_use_the_general_limiter_not_the_unauth_one() {
    let limits = RateLimits {
        general: RateLimiter::per_minute(0),
        unauthenticated: RateLimiter::per_minute(1),
        trust_proxy_headers: false,
    };
    let (app, state) = build_app(true, limits).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await; // exhausts the unauth bucket
    let token = write_token(&state, list_id).await;

    for _ in 0..5 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/lists")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "general limiter is disabled, must pass");
    }
}

#[tokio::test]
async fn forwarded_for_is_used_only_when_trusted() {
    // Trusted: two distinct X-Forwarded-For clients get separate buckets.
    let limits = RateLimits {
        general: RateLimiter::per_minute(0),
        unauthenticated: RateLimiter::per_minute(1),
        trust_proxy_headers: true,
    };
    let (app, _) = build_app(true, limits).await;
    for ip in ["203.0.113.1", "203.0.113.2"] {
        let mut req = json_req("POST", "/api/lists", list_body(Uuid::new_v4()));
        req.headers_mut().insert("x-forwarded-for", ip.parse().unwrap());
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "client {ip} has its own bucket");
    }

    // Untrusted: the header is ignored, so both share one bucket.
    let limits = RateLimits {
        general: RateLimiter::per_minute(0),
        unauthenticated: RateLimiter::per_minute(1),
        trust_proxy_headers: false,
    };
    let (app, _) = build_app(true, limits).await;
    let mut statuses = Vec::new();
    for ip in ["203.0.113.1", "203.0.113.2"] {
        let mut req = json_req("POST", "/api/lists", list_body(Uuid::new_v4()));
        req.headers_mut().insert("x-forwarded-for", ip.parse().unwrap());
        statuses.push(app.clone().oneshot(req).await.unwrap().status());
    }
    assert_eq!(statuses, vec![StatusCode::OK, StatusCode::TOO_MANY_REQUESTS]);
}

// ─── body limits ────────────────────────────────────────────────────────────

#[tokio::test]
async fn oversized_list_body_is_rejected() {
    let (app, _) = build_app(true, RateLimits::disabled()).await;
    let huge_name = "x".repeat(20 * 1024);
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
async fn sync_accepts_a_large_offline_backlog() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    let item_id = Uuid::new_v4();
    let mut mutations = vec![serde_json::json!({ "ItemAdd": {
        "id": item_id, "list_id": list_id, "title": "Milk", "completed": false, "position": 1.0, "updated_at": 1
    }})];
    // ~400 more mutations → well over the 16 KiB default limit, under the 2 MiB sync limit.
    for i in 0..400 {
        mutations.push(serde_json::json!({ "ItemSetComplete": {
            "id": item_id, "list_id": list_id, "completed": i % 2 == 0, "updated_at": 2 + i
        }}));
    }
    let body = serde_json::json!({ "mutations": mutations, "last_sync_timestamp": null, "device_id": "d" });
    assert!(serde_json::to_vec(&body).unwrap().len() > 16 * 1024);

    let mut req = json_req("POST", "/api/sync", body);
    req.headers_mut()
        .insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    let resp = app.oneshot(req).await.unwrap();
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
async fn sync_rejects_non_finite_position_and_over_long_title() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    // JSON has no NaN/inf literal. `1e999` is the closest thing; serde_json
    // rejects it as out of range before our validator runs, and the validator
    // is there in case a future deserializer maps it to +inf instead. Either
    // way the request must be a 400 and no row may be written.
    let raw = format!(
        r#"{{"mutations":[{{"ItemAdd":{{"id":"{}","list_id":"{}","title":"Milk","completed":false,"position":1e999,"updated_at":1}}}}],"last_sync_timestamp":null}}"#,
        Uuid::new_v4(),
        list_id
    );
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sync")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(raw))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let mut req = json_req(
        "POST",
        "/api/sync",
        serde_json::json!({ "mutations": [{ "ItemAdd": {
            "id": Uuid::new_v4(), "list_id": list_id, "title": "x".repeat(shared::MAX_TEXT_LEN + 1),
            "completed": false, "position": 1.0, "updated_at": 1
        }}], "last_sync_timestamp": null }),
    );
    req.headers_mut()
        .insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.db.get_items_for_list(list_id).await.unwrap().len(), 0);
}

// ─── BOOTSTRAP_AUTH=off ─────────────────────────────────────────────────────

#[tokio::test]
async fn bypass_mode_sync_and_reads_work_without_tokens() {
    let (app, state) = build_app(false, RateLimits::disabled()).await;
    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();
    create_list(&app, list_a).await;
    create_list(&app, list_b).await;

    // Sync mutations for two different lists in one batch, no token.
    let resp = app
        .clone()
        .oneshot(json_req(
            "POST",
            "/api/sync",
            serde_json::json!({ "mutations": [
                { "ItemAdd": { "id": Uuid::new_v4(), "list_id": list_a, "title": "A", "completed": false, "position": 1.0, "updated_at": 1 } },
                { "ItemAdd": { "id": Uuid::new_v4(), "list_id": list_b, "title": "B", "completed": false, "position": 1.0, "updated_at": 1 } }
            ], "last_sync_timestamp": null }),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "bypass mode must accept mutations for any list"
    );
    let body: serde_json::Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(
        body["mutations"].as_array().unwrap().len(),
        2,
        "returns every list's mutations"
    );

    assert_eq!(state.db.get_items_for_list(list_a).await.unwrap().len(), 1);
    assert_eq!(state.db.get_items_for_list(list_b).await.unwrap().len(), 1);

    // Reads return everything.
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/api/lists").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let lists: Vec<serde_json::Value> = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(lists.len(), 2);

    let resp = app
        .oneshot(Request::builder().uri("/api/items").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let items: Vec<serde_json::Value> = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(items.len(), 2);
}

// ─── bootstrap minting is one-shot ──────────────────────────────────────────

#[tokio::test]
async fn bootstrap_mint_is_atomic_and_one_shot() {
    use backend::capability::create_bootstrap_token_if_none;
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;

    // Ten racing mints: exactly one wins.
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

    // The HTTP endpoint reports the taken list as 400.
    let resp = app
        .oneshot(json_req(
            "POST",
            &format!("/api/lists/{list_id}/tokens"),
            serde_json::json!({ "permission": "write" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

// ─── header-based tokens on token-management endpoints ──────────────────────

#[tokio::test]
async fn token_management_accepts_authorization_header() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let list_id = Uuid::new_v4();
    create_list(&app, list_id).await;
    let token = write_token(&state, list_id).await;

    // Mint a share token with the header, no query string.
    let mut req = json_req(
        "POST",
        &format!("/api/lists/{list_id}/tokens/authorized"),
        serde_json::json!({ "permission": "read", "expires_at": null, "device_id": null }),
    );
    req.headers_mut()
        .insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let minted: serde_json::Value = serde_json::from_str(&body_string(resp).await).unwrap();
    let share = minted["token"].as_str().unwrap().to_string();

    // Info via header.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tokens/info")
                .header(header::AUTHORIZATION, format!("Bearer {share}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Revoke via header (write token revokes itself).
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/tokens/revoke")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // Missing token entirely → 403, not 400/422 from the query extractor.
    let resp = app
        .oneshot(Request::builder().uri("/api/tokens/info").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
