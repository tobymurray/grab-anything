use anyhow::Context;
use axum::http::HeaderValue;
use tower::ServiceBuilder;
use tower_http::{
    cors::{AllowOrigin, Any, CorsLayer},
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};
use tracing::info;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use backend::{
    config::Config,
    db::Database,
    rate_limit::{ConnectionLimiter, RateLimiter, RateLimits},
    router::{RouterOptions, build_router, loggable_uri},
    state::AppState,
};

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

    if config.compaction_interval_secs > 0 {
        let db = state.db.clone();
        let interval = std::time::Duration::from_secs(u64::from(config.compaction_interval_secs));
        let retention_ms = i64::from(config.mutation_retention_days) * 24 * 60 * 60 * 1000;
        tokio::spawn(async move {
            loop {
                let now = chrono::Utc::now().timestamp_millis();
                match db.compact(now, backend::db::COMPACT_AFTER_MS, retention_ms).await {
                    Ok(stats) => info!(?stats, "Compacted mutation log"),
                    Err(e) => tracing::error!(error = %e, "Mutation log compaction failed"),
                }
                tokio::time::sleep(interval).await;
            }
        });
    }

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
                    path = loggable_uri(req.uri()),
                    request_id,
                )
            }),
        )
        .layer(cors);

    let rate_limits = RateLimits {
        general: RateLimiter::per_minute(config.rate_limit_per_minute),
        unauthenticated: RateLimiter::per_minute(config.rate_limit_unauth_per_minute),
        ws_connections: ConnectionLimiter::new(config.ws_max_connections_per_client),
        trust_proxy_headers: config.trust_proxy_headers,
    };

    let app = build_router(
        state,
        RouterOptions {
            rate_limits,
            static_files_path: Some(config.static_files_path.clone()),
        },
    )
    .layer(middleware);

    info!("🌐 Starting server on {}", config.bind_address);

    let listener = tokio::net::TcpListener::bind(config.bind_address)
        .await
        .context(format!("Failed to bind to address: {}", config.bind_address))?;

    info!("✅ Server running at http://{}", config.bind_address);
    info!("📡 WebSocket endpoint: ws://{}/api/ws", config.bind_address);
    info!("");
    info!("🎯 Ready to accept connections!");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal()?)
    .await
    .context("Server error")?;

    info!("👋 Server stopped");
    Ok(())
}

/// Resolves on Ctrl-C or on the SIGTERM systemd sends, so requests in flight finish first.
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        info!("Shutting down");
    })
}
