//! Router construction shared by `main.rs` and the integration tests, so the
//! tests exercise the same route table, body limits and rate limits as
//! production.

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::Uri,
    middleware,
    routing::{delete, get, post},
};
use tower_http::services::ServeDir;

use crate::{handlers, rate_limit::RateLimits, state::AppState};

/// Body limit for ordinary JSON endpoints. A list or item request is a few
/// hundred bytes; 16 KiB leaves room for a 1,000-character title in any
/// encoding.
pub const DEFAULT_BODY_LIMIT: usize = 16 * 1024;

/// Body limit for `/api/sync`, which can legitimately carry a long offline
/// backlog. ~1 KiB per mutation upper bound → ~2,000 mutations.
pub const SYNC_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// Upper bound on a single WebSocket message / frame. The largest legitimate
/// message is one `UnifiedMutation` (a few KiB with a maximal title).
pub const WS_MAX_MESSAGE_BYTES: usize = 256 * 1024;

/// Options that vary between production and tests.
pub struct RouterOptions {
    pub rate_limits: RateLimits,
    /// When `Some`, serve static files from this directory as the fallback.
    pub static_files_path: Option<String>,
}

impl Default for RouterOptions {
    fn default() -> Self {
        Self {
            rate_limits: RateLimits::disabled(),
            static_files_path: None,
        }
    }
}

/// Build the API router. Outer middleware (tracing, CORS, request ids) is added
/// by the caller so tests can omit it.
pub fn build_router(state: AppState, opts: RouterOptions) -> Router {
    let api = Router::new()
        .route("/api/items", get(handlers::get_items).post(handlers::create_item))
        .route(
            "/api/items/{id}",
            post(handlers::update_item).delete(handlers::delete_item),
        )
        .route("/api/lists", get(handlers::get_lists).post(handlers::create_list))
        .route(
            "/api/sync",
            post(handlers::sync_mutations).layer(DefaultBodyLimit::max(SYNC_BODY_LIMIT)),
        )
        .route("/api/ws", get(handlers::websocket_handler))
        .route("/api/lists/{list_id}/tokens", post(handlers::create_list_token))
        .route(
            "/api/lists/{list_id}/tokens/authorized",
            post(handlers::create_list_token_authenticated),
        )
        .route("/api/tokens/revoke", delete(handlers::revoke_list_token))
        .route("/api/tokens/info", get(handlers::get_token_info))
        .route("/health", get(|| async { "OK" }))
        // Innermost DefaultBodyLimit wins, so /api/sync keeps its larger limit.
        .layer(DefaultBodyLimit::max(DEFAULT_BODY_LIMIT))
        .layer(middleware::from_fn_with_state(
            opts.rate_limits,
            crate::rate_limit::limit,
        ))
        .with_state(state);

    match opts.static_files_path {
        Some(path) => api.fallback_service(ServeDir::new(path).append_index_html_on_directories(true)),
        None => api,
    }
}

/// The part of a request URI that is safe to log. Query strings carry
/// capability tokens (`?token=`), so only the path is recorded.
pub fn loggable_uri(uri: &Uri) -> &str {
    uri.path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loggable_uri_drops_query() {
        let uri: Uri = "/api/sync?token=SECRET&x=1".parse().unwrap();
        assert_eq!(loggable_uri(&uri), "/api/sync");
        let plain: Uri = "/api/items".parse().unwrap();
        assert_eq!(loggable_uri(&plain), "/api/items");
    }
}
