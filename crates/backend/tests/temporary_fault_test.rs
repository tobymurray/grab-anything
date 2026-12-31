//! A fault of the server must not look like a verdict on the change: a device gives up a change for good only
//! on the latter.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use backend::{
    capability::create_token,
    db::Database,
    router::{RouterOptions, build_router},
    state::AppState,
};
use serde_json::{Value, json};
use shared::{Item, List, Mutation, Permission};
use sqlx::{Connection, Executor, SqliteConnection};
use tower::ServiceExt;
use uuid::Uuid;

struct Server {
    file: std::path::PathBuf,
    state: AppState,
    app: Router,
    list: List,
    token: String,
}

impl Server {
    async fn new() -> Self {
        let file = std::env::temp_dir().join(format!("temporary-fault-{}.db", Uuid::new_v4()));
        let state = AppState::new(Database::new(&format!("sqlite:{}", file.display())).await.unwrap());
        let pool = state.db.pool();
        // Every connection the pool will ever have.
        let mut open = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            open.push(pool.acquire().await.unwrap());
        }
        for connection in &mut open {
            connection.execute("PRAGMA busy_timeout = 20").await.unwrap();
        }
        drop(open);
        let list = List::new("Groceries", "a0", false);
        let add = Mutation::ListAdd(list.clone());
        state.db.apply_mutation(&add, 1, "d", 0).await.unwrap();
        let token = create_token(pool, list.id, Permission::Write, None, None)
            .await
            .unwrap();
        Self {
            file,
            app: build_router(state.clone(), RouterOptions::default()),
            list,
            token: token.token,
            state,
        }
    }

    /// Holds the database as another process would.
    async fn lock(&self, how: &'static str) -> SqliteConnection {
        let url = format!("sqlite:{}", self.file.display());
        let mut other = SqliteConnection::connect(&url).await.unwrap();
        other.execute(how).await.unwrap();
        other
    }

    async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::post(uri)
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn sync(&self, mutations: &[Mutation]) -> (StatusCode, Value) {
        self.post("/api/sync", json!({ "mutations": mutations, "since": 0 }))
            .await
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

#[tokio::test]
async fn a_locked_database_is_a_temporary_fault_wherever_a_change_arrives() {
    let server = Server::new().await;
    let add = Mutation::ItemAdd(Item::new(server.list.id, "Milk", "a0"));
    let new_list = json!({
        "list_id": Uuid::new_v4(), "name": "New", "position": "a0", "is_default": false,
        "token": Uuid::new_v4().simple().to_string(),
    });
    // The first lets others read, so that only the write itself fails.
    for how in ["BEGIN IMMEDIATE", "BEGIN EXCLUSIVE"] {
        let lock = server.lock(how).await;
        let answers = [
            server.sync(std::slice::from_ref(&add)).await,
            server.post("/api/lists", new_list.clone()).await,
            server.post("/api/items", json!({ "title": "Bread" })).await,
        ];
        for (status, body) in answers {
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{how}: {body}");
            let errcode = body["errcode"].as_str().unwrap();
            assert!(["DATABASE_ERROR", "INTERNAL_ERROR"].contains(&errcode), "{how}: {body}");
            let error = body["error"].as_str().unwrap();
            assert!(
                ["Database error", "Internal server error"].contains(&error),
                "{how}: {body}"
            );
        }
        lock.close().await.unwrap();
    }
    assert_eq!(server.sync(&[add]).await.0, StatusCode::OK);
    assert_eq!(server.post("/api/lists", new_list).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_change_that_can_never_be_applied_is_refused_with_the_reason() {
    let server = Server::new().await;
    let elsewhere = List::new("Other", "a1", false);
    let item = Item::new(elsewhere.id, "Milk", "a0");
    for m in [Mutation::ListAdd(elsewhere), Mutation::ItemAdd(item.clone())] {
        server.state.db.apply_mutation(&m, 1, "d", 0).await.unwrap();
    }
    let list_id = server.list.id;
    let (status, body) = server.sync(&[Mutation::ItemDelete { id: item.id, list_id }]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let expected = json!({ "errcode": "BAD_REQUEST", "error": format!("The item is not in list {list_id}") });
    assert_eq!(body, expected);
}
