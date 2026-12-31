/// Integration tests for WebSocket authentication.
///
/// Each test spins up a real TCP listener so that we can exercise the full WS
/// upgrade path.  The server uses a 200 ms auth timeout so tests run fast.
use std::time::Duration;

use backend::{capability::create_token, db::Database, handlers, models::DbList, state::AppState};
use futures::{SinkExt, StreamExt};
use shared::{List, Mutation, Permission, WsMessage};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as TMsg;
use uuid::Uuid;

// ─── helpers ────────────────────────────────────────────────────────────────

/// Build an AppState with a short auth timeout suitable for tests.
async fn build_test_state() -> AppState {
    let db = Database::new(":memory:").await.expect("in-memory DB");
    AppState::new_with_auth_timeout(db, Duration::from_millis(200))
}

/// Spin up a real TCP server on an ephemeral port and return its WS URL.
///
/// The server only registers the `/api/ws` route; tests that need to create
/// lists / tokens do so by calling the DB / capability layer directly.
async fn start_ws_server(state: AppState) -> String {
    use axum::{Router, routing::get};

    let app = Router::new()
        .route("/api/ws", get(handlers::websocket_handler))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    format!("ws://127.0.0.1:{port}/api/ws")
}

/// Create a list in the DB directly (no HTTP).
async fn db_create_list(state: &AppState, list_id: Uuid) {
    let list = DbList {
        id: list_id,
        name: "Test".to_string(),
        created_at: 1000,
        updated_at: 1000,
        position: "a0".to_string(),
        is_default: false,
    };
    state.db.create_list(&list).await.expect("create list");
}

/// Create a write capability token for `list_id` and return the raw token string.
async fn db_create_write_token(state: &AppState, list_id: Uuid) -> String {
    let cap = create_token(state.db.pool(), list_id, Permission::Write, None, None)
        .await
        .expect("create token");
    cap.token
}

/// Connect to the WS server, send an `Auth` message with the supplied tokens,
/// and return the deserialized `AuthAck`.
///
/// Panics if the server does not respond with `AuthAck` within 500 ms.
async fn connect_and_auth(
    ws_url: &str,
    tokens: Vec<String>,
) -> (
    impl futures::Sink<TMsg, Error = tokio_tungstenite::tungstenite::Error>,
    impl futures::Stream<Item = Result<TMsg, tokio_tungstenite::tungstenite::Error>>,
    Vec<Uuid>,
) {
    let (ws, _) = tokio_tungstenite::connect_async(ws_url).await.expect("connect");
    let (mut tx, mut rx) = ws.split();

    let auth_json = serde_json::to_string(&WsMessage::Auth {
        tokens,
        protocol: shared::PROTOCOL_VERSION,
    })
    .unwrap();
    tx.send(TMsg::Text(auth_json.into())).await.expect("send Auth");

    let ack_msg = tokio::time::timeout(Duration::from_millis(500), rx.next())
        .await
        .expect("timeout waiting for AuthAck")
        .expect("stream ended")
        .expect("ws error");

    let subscribed = if let TMsg::Text(text) = ack_msg {
        let ack: WsMessage = serde_json::from_str(&text).expect("parse AuthAck");
        match ack {
            WsMessage::AuthAck { subscribed_lists, .. } => subscribed_lists,
            other => panic!("Expected AuthAck, got {other:?}"),
        }
    } else {
        panic!("Expected text AuthAck frame");
    };

    (tx, rx, subscribed)
}

// ─── tests ───────────────────────────────────────────────────────────────────

/// An unauthenticated connection (no Auth message sent) must be closed by the
/// server after the auth timeout elapses.
#[tokio::test]
async fn test_ws_closes_after_auth_timeout() {
    let state = build_test_state().await;
    let ws_url = start_ws_server(state).await;

    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.expect("connect");
    let (_, mut rx) = ws.split();

    // Don't send Auth — the server should close us within ~200 ms.
    // Allow up to 600 ms total so we have a comfortable margin.
    let closed = tokio::time::timeout(Duration::from_millis(600), async {
        while let Some(msg) = rx.next().await {
            match msg {
                Ok(TMsg::Close(_)) | Err(_) => return true,
                _ => {} // unexpected frame before close — keep waiting
            }
        }
        true // stream ended (connection closed without explicit close frame)
    })
    .await
    .expect("Server should close the connection within the timeout window");

    assert!(closed);
}

/// Leaving the list out of the acknowledgement would say that its token is no good, and the client would wait
/// for changes that never come.
#[tokio::test]
async fn a_token_that_cannot_be_checked_closes_the_connection_unanswered() {
    let state = build_test_state().await;
    let ws_url = start_ws_server(state.clone()).await;
    state.db.pool().close().await;

    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.expect("connect");
    let auth = WsMessage::Auth {
        tokens: vec!["some token".into()],
        protocol: shared::PROTOCOL_VERSION,
    };
    let auth = serde_json::to_string(&auth).unwrap();
    ws.send(TMsg::Text(auth.into())).await.expect("send Auth");
    let answer = tokio::time::timeout(Duration::from_millis(600), ws.next()).await;
    let answer = answer.expect("closed at once");
    assert!(matches!(answer, None | Some(Ok(TMsg::Close(_)) | Err(_))), "{answer:?}");
}

/// A valid Auth message must produce an AuthAck listing the authorized list_ids.
#[tokio::test]
async fn test_ws_valid_auth_gets_authack_with_list() {
    let state = build_test_state().await;
    let list_id = Uuid::new_v4();
    db_create_list(&state, list_id).await;
    let token = db_create_write_token(&state, list_id).await;

    let ws_url = start_ws_server(state).await;
    let (_, _, subscribed) = connect_and_auth(&ws_url, vec![token]).await;

    assert_eq!(subscribed.len(), 1);
    assert_eq!(subscribed[0], list_id);
}

/// An Auth message with an invalid/unknown token results in an AuthAck with an
/// empty subscribed_lists (connection is still accepted, just subscribes to nothing).
#[tokio::test]
async fn test_ws_invalid_token_gets_empty_authack() {
    let state = build_test_state().await;
    let ws_url = start_ws_server(state).await;

    let (_, _, subscribed) = connect_and_auth(&ws_url, vec!["this-token-does-not-exist".to_string()]).await;

    assert!(
        subscribed.is_empty(),
        "Invalid token should produce no subscribed lists"
    );
}

/// Authenticating with two valid tokens for two different lists yields both
/// list_ids in the AuthAck.
#[tokio::test]
async fn test_ws_multi_list_auth() {
    let state = build_test_state().await;

    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();
    db_create_list(&state, list_a).await;
    db_create_list(&state, list_b).await;
    let token_a = db_create_write_token(&state, list_a).await;
    let token_b = db_create_write_token(&state, list_b).await;

    let ws_url = start_ws_server(state).await;
    let (_, _, subscribed) = connect_and_auth(&ws_url, vec![token_a, token_b]).await;

    let subscribed_set: std::collections::HashSet<Uuid> = subscribed.into_iter().collect();
    assert!(subscribed_set.contains(&list_a));
    assert!(subscribed_set.contains(&list_b));
    assert_eq!(subscribed_set.len(), 2);
}

/// The server must only forward mutations for lists the client is subscribed to.
/// Mutations for other lists must be silently dropped.
#[tokio::test]
async fn test_ws_only_receives_mutations_for_authorized_list() {
    let state = build_test_state().await;

    let list_a = Uuid::new_v4();
    let list_b = Uuid::new_v4();
    db_create_list(&state, list_a).await;
    db_create_list(&state, list_b).await;
    let token_a = db_create_write_token(&state, list_a).await;

    let ws_url = start_ws_server(state.clone()).await;
    let (_, mut rx, _) = connect_and_auth(&ws_url, vec![token_a]).await;

    // Broadcast a mutation for list_a — the client should receive it.
    let mut_a = Mutation::ListAdd(List {
        id: list_a,
        name: "List A".to_string(),
        created_at: 1000,
        updated_at: 1000,
        position: "a0".to_string(),
        is_default: false,
    });
    state.broadcast_to_list(list_a, 1, "test", mut_a);

    let received = tokio::time::timeout(Duration::from_millis(300), rx.next())
        .await
        .expect("should receive mutation for list_a within 300 ms")
        .expect("stream ended")
        .expect("ws error");

    let TMsg::Text(text) = received else {
        panic!("Expected text frame, got {received:?}");
    };
    let ws_msg: WsMessage = serde_json::from_str(&text).expect("parse mutation frame");
    assert!(
        matches!(ws_msg, WsMessage::Mutated { seq: 1, .. }),
        "Expected Mutated with seq 1"
    );

    // Broadcast a mutation for list_b — the client must NOT receive it.
    let mut_b = Mutation::ListAdd(List {
        id: list_b,
        name: "List B".to_string(),
        created_at: 1000,
        updated_at: 1000,
        position: "a1".to_string(),
        is_default: false,
    });
    state.broadcast_to_list(list_b, 1, "test", mut_b);

    // Allow a short window; nothing should arrive for list_b.
    let leaked = tokio::time::timeout(Duration::from_millis(150), rx.next()).await;
    assert!(
        leaked.is_err(),
        "Client must NOT receive mutations for list_b (token only covers list_a)"
    );
}

/// The server must reject (ignore) incoming mutations that target a list the
/// client is not authorized for.  The mutation must not be persisted or broadcast.
#[tokio::test]
async fn test_ws_rejects_mutation_for_unauthorized_list() {
    let state = build_test_state().await;

    let list_a = Uuid::new_v4();
    // list_b is intentionally NOT created in the DB: the test verifies that
    // an unauthorized client cannot persist a new list via the WebSocket.
    let list_b = Uuid::new_v4();
    db_create_list(&state, list_a).await;
    let token_a = db_create_write_token(&state, list_a).await;

    let ws_url = start_ws_server(state.clone()).await;
    let (mut tx, _, _) = connect_and_auth(&ws_url, vec![token_a]).await;

    // Subscribe a separate observer on the broadcast channel to detect leaks.
    let mut observer_rx = state.subscribe_mutations();

    // Send a mutation for list_b (which the client is NOT authorized for).
    let rogue = WsMessage::Mutate {
        mutation: Mutation::ListAdd(List {
            id: list_b,
            name: "Rogue".to_string(),
            created_at: 2000,
            updated_at: 2000,
            position: "a0".to_string(),
            is_default: false,
        }),
        device_id: "rogue".to_string(),
    };
    let rogue_json = serde_json::to_string(&rogue).unwrap();
    tx.send(TMsg::Text(rogue_json.into()))
        .await
        .expect("send rogue mutation");

    // Give the server a moment to process.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The broadcast channel should NOT have received the unauthorized mutation.
    let leaked = observer_rx.try_recv();
    assert!(
        leaked.is_err(),
        "Unauthorized mutation must not be broadcast; got: {leaked:?}"
    );

    // The list_b should not have been created in the DB.
    let in_db = state.db.get_list(list_b).await.unwrap();
    assert!(in_db.is_none(), "Unauthorized mutation must not be persisted in the DB");
}

/// Unlike `start_ws_server`, runs the middleware too.
async fn start_full_server(state: AppState, max_connections: u32) -> String {
    use backend::rate_limit::{ConnectionLimiter, RateLimits};
    use backend::router::{RouterOptions, build_router};

    let app = build_router(
        state,
        RouterOptions {
            rate_limits: RateLimits {
                ws_connections: ConnectionLimiter::new(max_connections),
                ..RateLimits::disabled()
            },
            static_files_path: None,
        },
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("ws://127.0.0.1:{port}/api/ws")
}

#[tokio::test]
async fn a_client_cannot_exceed_its_connection_cap_until_one_closes() {
    let state = build_test_state().await;
    let ws_url = start_full_server(state, 2).await;
    let first = connect_and_auth(&ws_url, vec![]).await;
    let _second = connect_and_auth(&ws_url, vec![]).await;

    match tokio_tungstenite::connect_async(&ws_url).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert_eq!(resp.status(), 429);
            assert!(resp.headers().contains_key("retry-after"));
        }
        other => panic!("expected 429, got {other:?}"),
    }

    drop(first);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio_tungstenite::connect_async(&ws_url).await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the closed connection's slot was never freed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_connection_that_stops_answering_pings_is_closed_and_others_are_kept() {
    let mut state = build_test_state().await;
    state.ws_idle_timeout = Duration::from_millis(600);
    let clients = state.ws_client_count.clone();
    let ws_url = start_full_server(state, 0).await;

    // Reading is what makes tungstenite answer pings, so the first client never does.
    let _silent = connect_and_auth(&ws_url, vec![]).await;
    let (_tx, mut rx, _) = connect_and_auth(&ws_url, vec![]).await;
    let ended = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(Ok(_)) = rx.next().await {}
    })
    .await;
    assert!(ended.is_err(), "a client that answers pings must stay connected");
    assert_eq!(clients.load(std::sync::atomic::Ordering::Relaxed), 1);
}
