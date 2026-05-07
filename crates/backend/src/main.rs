use anyhow::Context;
use axum::{
    Router,
    http::HeaderValue,
    routing::{get, post},
};
use tower::ServiceBuilder;
use tower_http::{
    cors::{AllowOrigin, Any, CorsLayer},
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    services::ServeDir,
    trace::TraceLayer,
};
use tracing::info;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use backend::{config::Config, db::Database, handlers, state::AppState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load environment variables from .env file
    dotenvy::dotenv().ok();

    // Initialize tracing
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "backend=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    info!("🚀 Starting Grab Anything Backend");

    // Load and validate configuration
    let config = Config::from_env().context("Failed to load configuration")?;
    config.validate().context("Configuration validation failed")?;
    config.print_summary();

    // Initialize database
    info!("📦 Initializing database...");
    let db = Database::new(&config.database_url)
        .await
        .context(format!("Failed to connect to database at: {}", config.database_url))?;
    info!("✅ Database initialized successfully");

    // Create app state
    let mut state = AppState::new(db);
    state.auth_required = config.auth_required;

    // Configure CORS with allowed origins
    let cors = if config.cors_origins.iter().any(|o| o == "*") {
        tracing::warn!("🔓 CORS configured to allow ALL origins (insecure for production!)");
        CorsLayer::new().allow_origin(Any).allow_methods(Any).allow_headers(Any)
    } else {
        tracing::info!("🔒 CORS allowed origins: {:?}", config.cors_origins);
        let origins: Vec<HeaderValue> = config
            .cors_origins
            .iter()
            .filter_map(|o| o.parse::<HeaderValue>().ok())
            .collect();
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods(Any)
            .allow_headers(Any)
    };

    // Middleware stack (ServiceBuilder applies outermost-first):
    // 1. SetRequestId  – generates X-Request-Id for each request
    // 2. PropagateRequestId – copies it to the response
    // 3. TraceLayer – creates a tracing span that includes the request ID
    // 4. CORS
    let middleware = ServiceBuilder::new()
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(
            TraceLayer::new_for_http().make_span_with(|req: &axum::http::Request<_>| {
                let request_id = req
                    .headers()
                    .get("x-request-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-");
                tracing::info_span!(
                    "request",
                    method = %req.method(),
                    uri = %req.uri(),
                    request_id,
                )
            }),
        )
        .layer(cors);

    // Build router
    let app = Router::new()
        // API routes
        .route("/api/items", get(handlers::get_items))
        .route("/api/items", post(handlers::create_item))
        .route("/api/items/{id}", post(handlers::update_item))
        .route("/api/items/{id}", axum::routing::delete(handlers::delete_item))
        .route("/api/lists", get(handlers::get_lists))
        .route("/api/lists", post(handlers::create_list))
        .route("/api/sync", post(handlers::sync_mutations))
        .route("/api/ws", get(handlers::websocket_handler))
        // Capability token management
        .route("/api/lists/{list_id}/tokens", post(handlers::create_list_token))
        .route(
            "/api/lists/{list_id}/tokens/authorized",
            post(handlers::create_list_token_authenticated),
        )
        .route("/api/tokens/revoke", axum::routing::delete(handlers::revoke_list_token))
        .route("/api/tokens/info", get(handlers::get_token_info))
        // Health check
        .route("/health", get(|| async { "OK" }))
        .layer(middleware)
        .with_state(state)
        // Serve static files - must be last
        .fallback_service(ServeDir::new(&config.static_files_path).append_index_html_on_directories(true));

    info!("🌐 Starting server on {}", config.bind_address);

    let listener = tokio::net::TcpListener::bind(config.bind_address)
        .await
        .context(format!("Failed to bind to address: {}", config.bind_address))?;

    info!("✅ Server running at http://{}", config.bind_address);
    info!("📡 WebSocket endpoint: ws://{}/api/ws", config.bind_address);
    info!("");
    info!("🎯 Ready to accept connections!");

    axum::serve(listener, app).await.context("Server error")?;

    Ok(())
}
