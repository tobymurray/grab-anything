//! What a `read` capability token can and cannot do, over HTTP and the WebSocket.
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use backend::{
    capability::create_token,
    db::Database,
    models::DbList,
    router::{RouterOptions, build_router},
    state::AppState,
};
use futures::{SinkExt, StreamExt};
use shared::{Item, ItemField, Mutation, Permission, SyncRequest, SyncResponse, WsMessage};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message as Frame};
use tower::ServiceExt;
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Long enough for the server to have processed or delivered a frame.
const SETTLE: Duration = Duration::from_millis(200);

struct Fixture {
    app: Router,
    state: AppState,
    list_id: Uuid,
    item: Item,
    read: String,
    write: String,
}

/// A list holding one item, with a read and a write token.
async fn fixture() -> Fixture {
    let db = Database::new(":memory:").await.expect("in-memory DB");
    let state = AppState::new_with_auth_timeout(db, Duration::from_millis(500));
    let list_id = Uuid::new_v4();
    add_list(&state, list_id).await;
    let item = Item::new_with_timestamp(list_id, "Milk", "a0", 1_000);
    state
        .db
        .apply_mutation(&Mutation::ItemAdd(item.clone()), 1_000, "owner", 0)
        .await
        .unwrap();
    Fixture {
        app: build_router(state.clone(), RouterOptions::default()),
        read: token(&state, list_id, Permission::Read).await,
        write: token(&state, list_id, Permission::Write).await,
        state,
        list_id,
        item,
    }
}

async fn add_list(state: &AppState, id: Uuid) {
    let list = DbList {
        id,
        name: "Groceries".to_string(),
        created_at: 1_000,
        updated_at: 1_000,
        position: "a0".to_string(),
        is_default: false,
    };
    state.db.create_list(&list).await.unwrap();
}

async fn token(state: &AppState, list_id: Uuid, permission: Permission) -> String {
    create_token(state.db.pool(), list_id, permission, None, None)
        .await
        .unwrap()
        .token
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn sync(
    app: &Router,
    token: &str,
    mutations: Vec<Mutation>,
    since: Option<i64>,
) -> (StatusCode, serde_json::Value) {
    let request = SyncRequest {
        mutations,
        since,
        device_id: Some("test".to_string()),
        protocol: shared::PROTOCOL_VERSION,
    };
    let body = serde_json::to_value(request).unwrap();
    send(app, "POST", "/api/sync", token, Some(body)).await
}

async fn connect(app: &Router, tokens: Vec<String>) -> (Socket, Vec<Uuid>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/api/ws", listener.local_addr().unwrap());
    let app = app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    send_frame(
        &mut socket,
        &WsMessage::Auth {
            tokens,
            protocol: shared::PROTOCOL_VERSION,
        },
    )
    .await;
    match next_frame(&mut socket).await {
        Some(WsMessage::AuthAck { subscribed_lists, .. }) => {
            // The server subscribes to broadcasts just after acknowledging.
            tokio::time::sleep(Duration::from_millis(50)).await;
            (socket, subscribed_lists)
        }
        other => panic!("expected AuthAck, got {other:?}"),
    }
}

async fn send_frame(socket: &mut Socket, message: &WsMessage) {
    let json = serde_json::to_string(message).unwrap();
    socket.send(Frame::Text(json.into())).await.unwrap();
}

async fn mutate(socket: &mut Socket, mutation: Mutation) {
    let message = WsMessage::Mutate {
        mutation,
        device_id: "test".to_string(),
    };
    send_frame(socket, &message).await;
    tokio::time::sleep(SETTLE).await;
}

/// The next protocol frame, or `None` if nothing arrives in time or the socket closed.
async fn next_frame(socket: &mut Socket) -> Option<WsMessage> {
    match tokio::time::timeout(SETTLE, socket.next()).await {
        Ok(Some(Ok(Frame::Text(text)))) => Some(serde_json::from_str(&text).unwrap()),
        _ => None,
    }
}

async fn socket_is_closed(socket: &mut Socket) -> bool {
    matches!(
        tokio::time::timeout(SETTLE, socket.next()).await,
        Ok(None | Some(Ok(Frame::Close(_)) | Err(_)))
    )
}

fn rename(item: &Item, list_id: Uuid, title: &str) -> Mutation {
    Mutation::ItemSet {
        id: item.id,
        list_id,
        field: ItemField::Title(title.to_string()),
        updated_at: item.updated_at + 1_000,
    }
}

async fn titles(state: &AppState, list_id: Uuid) -> Vec<String> {
    let items = state.db.get_items_for_list(list_id).await.unwrap();
    items.into_iter().map(|i| i.title).collect()
}

#[tokio::test]
async fn a_read_token_pulls_the_snapshot_and_later_changes() {
    let f = fixture().await;

    let (status, body) = sync(&f.app, &f.read, vec![], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first: SyncResponse = serde_json::from_value(body).unwrap();
    let snapshot = first.snapshot.expect("first contact returns a snapshot");
    assert_eq!(snapshot.list.id, f.list_id);
    assert_eq!(snapshot.items.len(), 1);

    let (status, _) = sync(
        &f.app,
        &f.write,
        vec![rename(&f.item, f.list_id, "Oat milk")],
        Some(first.cursor),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = sync(&f.app, &f.read, vec![], Some(first.cursor)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second: SyncResponse = serde_json::from_value(body).unwrap();
    assert_eq!(second.mutations, vec![rename(&f.item, f.list_id, "Oat milk")]);
    assert_eq!(second.cursor, first.cursor + 1);
}

#[tokio::test]
async fn a_sync_with_mutations_is_rejected_whole_for_a_read_token() {
    let f = fixture().await;
    let mut broadcasts = f.state.subscribe_mutations();
    let cursor = f.state.db.list_cursor(f.list_id).await.unwrap();
    let added = Item::new_with_timestamp(f.list_id, "Smuggled", "a1", 2_000);

    let batch = vec![Mutation::ItemAdd(added), rename(&f.item, f.list_id, "Changed")];
    let (status, body) = sync(&f.app, &f.read, batch, None).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errcode"], "INSUFFICIENT_PERMISSION");
    assert_eq!(titles(&f.state, f.list_id).await, ["Milk"]);
    assert_eq!(f.state.db.list_cursor(f.list_id).await.unwrap(), cursor);
    assert!(broadcasts.try_recv().is_err());
}

#[tokio::test]
async fn a_read_token_receives_its_lists_broadcasts() {
    let f = fixture().await;
    let (mut socket, subscribed) = connect(&f.app, vec![f.read.clone()]).await;
    assert_eq!(subscribed, [f.list_id]);

    sync(&f.app, &f.write, vec![rename(&f.item, f.list_id, "Oat milk")], None).await;

    match next_frame(&mut socket).await {
        Some(WsMessage::Mutated { mutation, .. }) => assert_eq!(mutation, rename(&f.item, f.list_id, "Oat milk")),
        other => panic!("expected the rename, got {other:?}"),
    }
}

#[tokio::test]
async fn a_read_token_cannot_write_over_the_websocket() {
    let f = fixture().await;
    let mut broadcasts = f.state.subscribe_mutations();
    let (mut socket, _) = connect(&f.app, vec![f.read.clone()]).await;

    mutate(&mut socket, rename(&f.item, f.list_id, "Defaced")).await;
    assert_eq!(titles(&f.state, f.list_id).await, ["Milk"]);

    mutate(&mut socket, Mutation::ListDelete(f.list_id)).await;
    assert!(f.state.db.get_list(f.list_id).await.unwrap().is_some());
    assert!(broadcasts.try_recv().is_err());
}

#[tokio::test]
async fn a_change_with_an_over_long_device_id_is_ignored() {
    let f = fixture().await;
    let (mut socket, _) = connect(&f.app, vec![f.write.clone()]).await;
    for (len, expected) in [
        (shared::MAX_DEVICE_ID_LEN + 1, "Milk"),
        (shared::MAX_DEVICE_ID_LEN, "Oat milk"),
    ] {
        let message = WsMessage::Mutate {
            mutation: rename(&f.item, f.list_id, "Oat milk"),
            device_id: "x".repeat(len),
        };
        send_frame(&mut socket, &message).await;
        tokio::time::sleep(SETTLE).await;
        assert_eq!(titles(&f.state, f.list_id).await, [expected]);
    }
}

#[tokio::test]
async fn a_socket_holding_read_and_write_tokens_for_a_list_can_write() {
    let f = fixture().await;
    for tokens in [[&f.read, &f.write], [&f.write, &f.read]] {
        let (mut socket, _) = connect(&f.app, tokens.map(String::clone).to_vec()).await;
        let added = Item::new_with_timestamp(f.list_id, "Eggs", "a1", 2_000);
        let id = added.id;
        mutate(&mut socket, Mutation::ItemAdd(added)).await;
        assert!(f.state.db.get_item(id).await.unwrap().is_some());
    }
}

/// Anyone can create a list and so hold a write token for it. Naming that list in a
/// mutation must not reach an item that lives in another list.
#[tokio::test]
async fn a_write_token_for_one_list_cannot_change_another_lists_items() {
    let f = fixture().await;
    let own_list = Uuid::new_v4();
    add_list(&f.state, own_list).await;
    let own_token = token(&f.state, own_list, Permission::Write).await;
    let (mut socket, _) = connect(&f.app, vec![own_token.clone(), f.read.clone()]).await;

    let forged = vec![
        rename(&f.item, own_list, "Defaced"),
        Mutation::ItemSet {
            id: f.item.id,
            list_id: own_list,
            field: ItemField::Completed(true),
            updated_at: 3_000,
        },
        Mutation::ItemSet {
            id: f.item.id,
            list_id: own_list,
            field: ItemField::Position("b00".to_string()),
            updated_at: 4_000,
        },
        Mutation::ItemDelete {
            id: f.item.id,
            list_id: own_list,
        },
    ];
    for mutation in forged {
        sync(&f.app, &own_token, vec![mutation.clone()], None).await;
        mutate(&mut socket, mutation.clone()).await;
        let stored = f.state.db.get_item(f.item.id).await.unwrap();
        let stored = stored.unwrap_or_else(|| panic!("{} deleted the item", mutation.mutation_type()));
        assert_eq!(
            stored.to_item(),
            f.item,
            "{} changed the item",
            mutation.mutation_type()
        );
    }
}

#[tokio::test]
async fn revoking_a_token_cuts_off_its_open_socket() {
    for permission in [Permission::Read, Permission::Write] {
        let f = fixture().await;
        let shared = token(&f.state, f.list_id, permission).await;
        let (mut socket, _) = connect(&f.app, vec![shared.clone()]).await;
        backend::capability::revoke_token(f.state.db.pool(), &shared)
            .await
            .unwrap();

        mutate(&mut socket, rename(&f.item, f.list_id, "Defaced")).await;
        assert_eq!(titles(&f.state, f.list_id).await, ["Milk"], "a revoked token wrote");

        sync(&f.app, &f.write, vec![rename(&f.item, f.list_id, "Private")], None).await;
        assert!(
            socket_is_closed(&mut socket).await,
            "the change must not reach a revoked token; its socket closes so the client re-authenticates"
        );
    }
}

#[tokio::test]
async fn a_read_token_is_told_when_its_list_is_deleted() {
    let f = fixture().await;
    let (mut socket, _) = connect(&f.app, vec![f.read.clone()]).await;

    sync(&f.app, &f.write, vec![Mutation::ListDelete(f.list_id)], Some(0)).await;

    match next_frame(&mut socket).await {
        Some(WsMessage::Mutated { mutation, .. }) => assert_eq!(mutation, Mutation::ListDelete(f.list_id)),
        other => panic!("expected the deletion, got {other:?}"),
    }
    let (status, body) = sync(&f.app, &f.read, vec![], None).await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(body["errcode"], "LIST_DELETED");
}

#[tokio::test]
async fn a_read_token_reads_but_cannot_write_or_manage_access() {
    let f = fixture().await;
    let list = f.list_id;
    let item = f.item.id;

    for uri in ["/api/items", "/api/lists", "/api/tokens/info"] {
        let (status, body) = send(&f.app, "GET", uri, &f.read, None).await;
        assert_eq!(status, StatusCode::OK, "GET {uri}: {body}");
    }

    let mint = serde_json::json!({ "permission": "write", "expires_at": null });
    let refused = [
        (
            "POST",
            "/api/items".to_string(),
            Some(serde_json::json!({ "title": "x" })),
        ),
        (
            "POST",
            format!("/api/items/{item}"),
            Some(serde_json::json!({ "title": "x" })),
        ),
        ("DELETE", format!("/api/items/{item}"), None),
        ("GET", format!("/api/lists/{list}/tokens"), None),
        ("DELETE", format!("/api/lists/{list}/tokens/1"), None),
        ("POST", format!("/api/lists/{list}/tokens/authorized"), Some(mint)),
        ("DELETE", "/api/tokens/revoke".to_string(), None),
    ];
    for (method, uri, body) in refused {
        let (status, body) = send(&f.app, method, &uri, &f.read, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
        assert_eq!(body["errcode"], "INSUFFICIENT_PERMISSION", "{method} {uri}");
    }
    assert_eq!(titles(&f.state, list).await, ["Milk"]);
}
