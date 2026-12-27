use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::{create_token, revoke_token},
    db::Database,
    rate_limit::{ConnectionLimiter, RateLimiter, RateLimits},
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
        ws_connections: ConnectionLimiter::new(0),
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
    serde_json::json!({ "list_id": id, "name": "Test", "position": "a0", "is_default": false, "token": Uuid::new_v4().simple().to_string() })
}

fn list_body_forwarded_from(ip: &str) -> Request<Body> {
    let mut req = json_req("POST", "/api/lists", list_body(Uuid::new_v4()));
    req.headers_mut().insert("x-forwarded-for", ip.parse().unwrap());
    req
}

fn item_add(list_id: Uuid, title: &str) -> serde_json::Value {
    serde_json::json!({ "ItemAdd": {
        "id": Uuid::new_v4(), "list_id": list_id, "title": title, "completed": false, "position": "a0", "updated_at": 1
    }})
}

fn sync_body(mutations: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({ "mutations": mutations, "since": null })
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
            serde_json::json!({ "list_id": Uuid::new_v4(), "name": huge_name, "position": "a0", "is_default": false, "token": Uuid::new_v4().simple().to_string() }),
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
        "id": item_id, "list_id": list_id, "title": "Milk", "completed": false, "position": "a0", "updated_at": 1
    }})];
    for i in 0..400 {
        mutations.push(serde_json::json!({ "ItemSet": {
            "id": item_id, "list_id": list_id, "field": { "Completed": i % 2 == 0 }, "updated_at": 2 + i
        }}));
    }
    let body = serde_json::json!({ "mutations": mutations, "since": null, "device_id": "d" });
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
            serde_json::json!({ "list_id": id, "name": "x".repeat(shared::MAX_TEXT_LEN + 1), "position": "a0", "is_default": false, "token": Uuid::new_v4().simple().to_string() }),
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
        r#"{{"mutations":[{{"ItemAdd":{{"id":"{}","list_id":"{}","title":"Milk","completed":false,"position":1e999,"updated_at":1}}}}],"since":null}}"#,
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
async fn an_over_long_device_id_is_refused_and_not_stored() {
    let (app, state) = build_app(true, unauth_limit(0, false)).await;
    let list_id = Uuid::new_v4();
    let post = async |uri: &str, token: &str, mut body: serde_json::Value, len: usize| {
        body["device_id"] = "x".repeat(len).into();
        let req = bearer(json_req("POST", uri, body), token);
        app.clone().oneshot(req).await.unwrap().status()
    };
    let max = shared::MAX_DEVICE_ID_LEN;

    let list = list_body(list_id);
    let token = list["token"].as_str().unwrap().to_string();
    assert_eq!(
        post("/api/lists", &token, list.clone(), max + 1).await,
        StatusCode::BAD_REQUEST
    );
    assert!(state.db.get_list(list_id).await.unwrap().is_none());
    assert_eq!(post("/api/lists", &token, list, max).await, StatusCode::OK);

    let sync = sync_body(vec![item_add(list_id, "Milk")]);
    assert_eq!(
        post("/api/sync", &token, sync.clone(), max + 1).await,
        StatusCode::BAD_REQUEST
    );
    assert!(state.db.get_items_for_list(list_id).await.unwrap().is_empty());
    assert_eq!(post("/api/sync", &token, sync, max).await, StatusCode::OK);

    let uri = format!("/api/lists/{list_id}/tokens/authorized");
    let link = serde_json::json!({ "permission": "read" });
    assert_eq!(post(&uri, &token, link.clone(), max + 1).await, StatusCode::BAD_REQUEST);
    assert_eq!(post(&uri, &token, link, max).await, StatusCode::OK);
}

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
        4,
        "both ListAdds and both ItemAdds"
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

// ─── registering a list ─────────────────────────────────────────────────────

fn list_body_with(id: Uuid, token: &str) -> serde_json::Value {
    let mut body = list_body(id);
    body["token"] = token.into();
    body
}

async fn register(app: &Router, id: Uuid, token: &str) -> axum::response::Response {
    let req = json_req("POST", "/api/lists", list_body_with(id, token));
    app.clone().oneshot(req).await.unwrap()
}

#[tokio::test]
async fn a_new_list_is_usable_with_the_token_it_was_created_with() {
    let (app, _) = build_app(true, RateLimits::disabled()).await;
    let id = Uuid::new_v4();
    let token = Uuid::new_v4().simple().to_string();
    assert_eq!(register(&app, id, &token).await.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(bearer(
            json_req("POST", "/api/sync", sync_body(vec![item_add(id, "Milk")])),
            &token,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let again = register(&app, id, &token).await;
    assert_eq!(again.status(), StatusCode::OK, "a lost response can be retried");
    assert_eq!(body_json(again).await["name"], "Test");
}

#[tokio::test]
async fn nobody_else_can_claim_a_list_by_its_id() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let id = Uuid::new_v4();
    create_list(&app, id).await;
    let other_list = Uuid::new_v4();
    let other_token = Uuid::new_v4().simple().to_string();
    register(&app, other_list, &other_token).await;

    for token in [Uuid::new_v4().simple().to_string(), other_token] {
        let resp = register(&app, id, &token).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let body = body_string(resp).await;
        assert!(body.contains("LIST_TAKEN"));
        assert!(!body.contains("\"name\""), "the list's name must not leak: {body}");
    }

    // A list without any token, however it came to exist, is not claimable either.
    let orphan = shared::List {
        id: Uuid::new_v4(),
        name: "Orphan".into(),
        created_at: 1,
        updated_at: 1,
        position: "a0".into(),
        is_default: false,
    };
    let add = shared::Mutation::ListAdd(orphan.clone());
    state.db.apply_mutation(&add, 1, "test", 0).await.unwrap();
    let resp = register(&app, orphan.id, &Uuid::new_v4().simple().to_string()).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    let mint_without_a_token = json_req(
        "POST",
        &format!("/api/lists/{}/tokens", orphan.id),
        serde_json::json!({ "permission": "write" }),
    );
    let resp = app.oneshot(mint_without_a_token).await.unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn registering_again_with_a_revoked_token_says_so() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let (id, token) = (Uuid::new_v4(), Uuid::new_v4().simple().to_string());
    register(&app, id, &token).await;
    revoke_token(state.db.pool(), &token).await.unwrap();
    let body = body_string(register(&app, id, &token).await).await;
    assert!(body.contains("TOKEN_REVOKED"), "{body}");
}

#[tokio::test]
async fn concurrent_claims_of_one_id_have_one_winner() {
    // A file, not ":memory:", so the pool's connections share one database.
    let path = std::env::temp_dir().join(format!("grab-anything-claims-{}.db", Uuid::new_v4()));
    let db = Database::new(&format!("sqlite:{}", path.display())).await.unwrap();
    let app = build_router(AppState::new(db), RouterOptions::default());
    let id = Uuid::new_v4();
    let claims = (0..10).map(|_| {
        let app = app.clone();
        tokio::spawn(async move { register(&app, id, &Uuid::new_v4().simple().to_string()).await.status() })
    });
    let mut statuses = Vec::new();
    for claim in claims.collect::<Vec<_>>() {
        statuses.push(claim.await.unwrap());
    }
    for suffix in ["", "-shm", "-wal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let count = |s| statuses.iter().filter(|x| **x == s).count();
    assert_eq!(
        (count(StatusCode::OK), count(StatusCode::CONFLICT)),
        (1, 9),
        "{statuses:?}"
    );
}

#[tokio::test]
async fn a_deleted_list_cannot_be_registered_again() {
    let (app, state) = build_app(true, RateLimits::disabled()).await;
    let id = Uuid::new_v4();
    let token = Uuid::new_v4().simple().to_string();
    register(&app, id, &token).await;
    let delete = shared::Mutation::ListDelete(id);
    state.db.apply_mutation(&delete, 1, "test", 0).await.unwrap();

    assert_eq!(register(&app, id, &token).await.status(), StatusCode::GONE);
    let stranger = Uuid::new_v4().simple().to_string();
    assert_eq!(register(&app, id, &stranger).await.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn weak_or_malformed_tokens_are_rejected() {
    let (app, _) = build_app(true, RateLimits::disabled()).await;
    for token in ["", "short", &"x".repeat(65), "has spaces in it, 22 chars+"] {
        let resp = register(&app, Uuid::new_v4(), token).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{token:?}");
    }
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
