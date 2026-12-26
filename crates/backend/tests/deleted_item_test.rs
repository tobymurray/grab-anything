//! Once an item is deleted from a list, no late or repeated change may bring it back.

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
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use shared::{Item, ItemField, List, ListField, Mutation, Permission, SyncResponse, WsMessage};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;
use uuid::Uuid;

struct Server {
    app: Router,
    state: AppState,
}

struct TestList {
    id: Uuid,
    token: String,
}

impl Server {
    async fn new() -> Self {
        Self::with(Database::new(":memory:").await.unwrap())
    }

    fn with(db: Database) -> Self {
        Self::with_state(AppState::new(db))
    }

    fn with_state(state: AppState) -> Self {
        let options = RouterOptions {
            rate_limits: RateLimits::disabled(),
            static_files_path: None,
        };
        Self {
            app: build_router(state.clone(), options),
            state,
        }
    }

    async fn list(&self) -> TestList {
        let list = List::new("L", "a0", false);
        let id = list.id;
        self.apply(&Mutation::ListAdd(list)).await;
        let token = create_token(self.state.db.pool(), id, Permission::Write, None, None)
            .await
            .unwrap()
            .token;
        TestList { id, token }
    }

    async fn apply(&self, mutation: &Mutation) {
        self.state.db.apply_mutation(mutation, 1, "d", 0).await.unwrap();
    }

    async fn request(&self, method: &str, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.clone().oneshot(request).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn sync(&self, list: &TestList, since: Option<i64>, mutations: &[Mutation]) -> SyncResponse {
        let body = json!({ "mutations": mutations, "since": since, "device_id": "d",
                           "protocol": shared::PROTOCOL_VERSION });
        let (status, body) = self.request("POST", "/api/sync", &list.token, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value(body).unwrap()
    }

    async fn titles(&self, list: &TestList) -> Vec<String> {
        let items = self.state.db.get_items_for_list(list.id).await.unwrap();
        items.into_iter().map(|i| i.title).collect()
    }

    async fn head(&self, list: &TestList) -> i64 {
        self.state.db.list_cursor(list.id).await.unwrap()
    }
}

fn add(list: &TestList, title: &str) -> Mutation {
    Mutation::ItemAdd(Item::new(list.id, title, "a0"))
}

fn delete(list: &TestList, added: &Mutation) -> Mutation {
    Mutation::ItemDelete {
        id: added.target_id(),
        list_id: list.id,
    }
}

#[tokio::test]
async fn a_repeated_add_is_refused_without_a_trace_and_the_rest_of_the_batch_lands() {
    let server = Server::new().await;
    let list = server.list().await;
    let gone = add(&list, "gone");
    server.sync(&list, None, &[gone.clone(), delete(&list, &gone)]).await;
    let head = server.head(&list).await;

    let mut broadcasts = server.state.subscribe_mutations();
    let eggs = add(&list, "eggs");
    let response = server
        .sync(&list, Some(head), &[add(&list, "milk"), gone.clone(), eggs.clone()])
        .await;

    assert_eq!(server.titles(&list).await, ["milk", "eggs"]);
    assert_eq!(server.head(&list).await, head + 2, "a refused add takes no number");
    assert_eq!(response.cursor, head + 2);
    assert_eq!(broadcasts.recv().await.unwrap().seq, head + 1);
    assert_eq!(broadcasts.recv().await.unwrap().mutation, eggs);
    assert!(broadcasts.try_recv().is_err());
    // The device may have the item, with a cursor already past its deletion.
    assert_eq!(response.mutations.last(), Some(&delete(&list, &gone)));

    let snapshot = server.sync(&list, None, std::slice::from_ref(&gone)).await;
    assert_eq!(snapshot.snapshot.unwrap().items.len(), 2);
    assert_eq!(snapshot.mutations, [delete(&list, &gone)]);
}

#[tokio::test]
async fn a_deletion_is_remembered_after_the_log_is_pruned() {
    let server = Server::new().await;
    let list = server.list().await;
    let gone = add(&list, "gone");
    server.sync(&list, None, &[gone.clone(), delete(&list, &gone)]).await;
    let far_future = shared::current_timestamp_ms() + 1_000_000;
    server
        .state
        .db
        .compact(far_future, COMPACT_AFTER_MS, 1_000)
        .await
        .unwrap();
    let log = server.state.db.mutations_after(list.id, 0).await.unwrap();
    assert!(log.is_empty());

    server.sync(&list, None, &[gone]).await;
    assert!(server.titles(&list).await.is_empty());
}

#[tokio::test]
async fn an_add_that_arrives_after_its_deletion_is_refused() {
    let server = Server::new().await;
    let list = server.list().await;
    let gone = add(&list, "gone");
    server.sync(&list, None, &[delete(&list, &gone)]).await;
    server.sync(&list, None, &[gone]).await;
    assert!(server.titles(&list).await.is_empty());
}

#[tokio::test]
async fn an_item_deleted_over_rest_stays_deleted() {
    let server = Server::new().await;
    let list = server.list().await;
    let gone = add(&list, "gone");
    server.sync(&list, None, std::slice::from_ref(&gone)).await;
    let uri = format!("/api/items/{}", gone.target_id());
    let (status, _) = server.request("DELETE", &uri, &list.token, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    server.sync(&list, None, &[gone]).await;
    assert!(server.titles(&list).await.is_empty());
}

#[tokio::test]
async fn an_add_repeated_over_the_websocket_is_neither_applied_nor_broadcast() {
    let server = Server::new().await;
    let list = server.list().await;
    let gone = add(&list, "gone");
    server.sync(&list, None, &[gone.clone(), delete(&list, &gone)]).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/api/ws", listener.local_addr().unwrap());
    let app = server.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let eggs = add(&list, "eggs");
    let mutate = |mutation| WsMessage::Mutate {
        mutation,
        device_id: "d".into(),
    };
    for message in [
        WsMessage::Auth {
            tokens: vec![list.token.clone()],
            protocol: shared::PROTOCOL_VERSION,
        },
        mutate(gone),
        mutate(eggs.clone()),
    ] {
        let text = serde_json::to_string(&message).unwrap();
        ws.send(Message::Text(text.into())).await.unwrap();
    }

    let first = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = ws.next().await.unwrap().unwrap()
                && let WsMessage::Mutated { mutation, .. } = serde_json::from_str(&text).unwrap()
            {
                return mutation;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(first, eggs);
    assert_eq!(server.titles(&list).await, ["eggs"]);
}

#[tokio::test]
async fn a_deletion_only_counts_in_its_own_list() {
    let server = Server::new().await;
    let (list, other) = (server.list().await, server.list().await);
    let gone = add(&list, "gone");
    server.sync(&list, None, &[gone.clone(), delete(&list, &gone)]).await;

    // Another list may use the id, and that must not fail a late add here.
    let mut reused = Item::new(other.id, "reused", "a0");
    reused.id = gone.target_id();
    server.sync(&other, None, &[Mutation::ItemAdd(reused)]).await;
    assert_eq!(server.titles(&other).await, ["reused"]);
    server.sync(&list, None, &[gone, add(&list, "eggs")]).await;
    assert_eq!(server.titles(&list).await, ["eggs"]);

    // Deleting an id in advance blocks nobody else from adding it.
    let milk = add(&list, "milk");
    server.sync(&other, None, &[delete(&other, &milk)]).await;
    server.sync(&list, None, &[milk]).await;
    assert_eq!(server.titles(&list).await, ["eggs", "milk"]);
}

#[tokio::test]
async fn any_change_to_a_deleted_item_is_answered_with_its_deletion() {
    let server = Server::new().await;
    let (list, other) = (server.list().await, server.list().await);
    let gone = add(&list, "gone");
    let (id, list_id, updated_at) = (gone.target_id(), list.id, i64::MAX / 4);
    server.sync(&list, None, &[gone.clone(), delete(&list, &gone)]).await;
    // Someone else using the id must not turn these into errors, which would fail the whole batch.
    let mut reused = Item::new(other.id, "reused", "a0");
    reused.id = id;
    server.sync(&other, None, &[Mutation::ItemAdd(reused)]).await;

    let head = server.head(&list).await;
    let set = |field| Mutation::ItemSet {
        id,
        list_id,
        field,
        updated_at,
    };
    for change in [
        set(ItemField::Title("back".into())),
        set(ItemField::Completed(true)),
        set(ItemField::Position("a1".into())),
        set(ItemField::Notes("back".into())),
        delete(&list, &gone),
    ] {
        let response = server.sync(&list, Some(head), std::slice::from_ref(&change)).await;
        assert_eq!(response.mutations, [delete(&list, &gone)], "{change:?}");
        assert_eq!(response.cursor, head);
    }
    assert_eq!(server.titles(&other).await, ["reused"]);
}

#[tokio::test]
async fn without_token_checks_a_device_still_learns_what_was_deleted() {
    let mut state = AppState::new(Database::new(":memory:").await.unwrap());
    state.auth_required = false;
    let server = Server::with_state(state);
    let list = server.list().await;
    let (gone, kept) = (add(&list, "gone"), add(&list, "kept"));
    server.sync(&list, None, &[gone.clone(), kept.clone()]).await;
    server.sync(&list, None, &[delete(&list, &gone)]).await;
    let head = server.sync(&list, None, &[]).await.cursor;

    // Accepting a share link drops the cursor but not the items; sending the item again must not help it.
    for (since, sent) in [
        (None, vec![]),
        (None, vec![gone.clone()]),
        (Some(head), vec![gone.clone()]),
    ] {
        let mut items = Vec::new();
        gone.apply_to_items(&mut items);
        kept.apply_to_items(&mut items);
        for mutation in server.sync(&list, since, &sent).await.mutations {
            mutation.apply_to_items(&mut items);
        }
        let titles: Vec<_> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["kept"], "since {since:?}, sent {sent:?}");
    }
}

#[tokio::test]
async fn deleting_an_item_with_the_lists_own_id_does_not_block_the_list() {
    let server = Server::new().await;
    let list = server.list().await;
    let id = list.id;
    let rename = Mutation::ListSet {
        id,
        field: ListField::Name("Renamed".into()),
        updated_at: i64::MAX / 4,
    };
    server
        .sync(&list, None, &[Mutation::ItemDelete { id, list_id: id }, rename])
        .await;
    assert_eq!(server.state.db.get_list(id).await.unwrap().unwrap().name, "Renamed");
}

async fn remembered(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM deleted_items")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn deleting_the_list_forgets_its_deleted_items() {
    let server = Server::new().await;
    let list = server.list().await;
    let gone = add(&list, "gone");
    server.sync(&list, None, &[gone.clone(), delete(&list, &gone)]).await;
    assert_eq!(remembered(&server.state.db).await, 1);
    server.apply(&Mutation::ListDelete(list.id)).await;
    server.apply(&delete(&list, &gone)).await;
    assert_eq!(remembered(&server.state.db).await, 0);
}
