use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, Method, StatusCode},
    routing::get,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tower_http::cors::{Any, CorsLayer};

// Shared in-memory state
#[derive(Clone, Default)]
struct AppState {
    items: Arc<Mutex<Vec<Item>>>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Item {
    id: u32,
    name: String,
}

#[tokio::main]
async fn main() {
    // Initialize tracing
    tracing_subscriber::fmt::init();

    // Initialize state
    let state = AppState::default();

    // CORS layer
    let cors = CorsLayer::new()
        .allow_origin(HeaderValue::from_static("http://localhost:8080"))
        .allow_methods(vec![Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers(Any)
        .max_age(Duration::from_secs(3600));

    // Build application with routes and CORS
    let app = Router::new()
        .route("/", get(root))
        .route("/items", get(get_items).post(add_item))
        .with_state(state)
        .layer(cors);

    // Bind to address and serve
    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap();
    println!("Server running on http://0.0.0.0:3000");
    axum::serve(listener, app).await.unwrap();
}

// Root handler
async fn root() -> &'static str {
    "Hello, Grocery List!"
}

// Get all items
async fn get_items(State(state): State<AppState>) -> Json<Vec<Item>> {
    let items = state.items.lock().await;
    Json(items.clone())
}

// Add an item
async fn add_item(
    State(state): State<AppState>,
    Json(new_item): Json<Item>,
) -> (StatusCode, Json<Item>) {
    let mut items = state.items.lock().await;
    items.push(new_item.clone());
    (StatusCode::CREATED, Json(new_item))
}
