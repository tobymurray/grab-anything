use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::Uri,
    middleware,
    routing::{delete, get, post},
};
use tower_http::services::ServeDir;

use crate::{handlers, rate_limit::RateLimits, state::AppState};

pub const DEFAULT_BODY_LIMIT: usize = 16 * 1024;

/// Fits an item with a full title and notes ([`shared::MAX_NOTES_LEN`]) at four bytes a char.
pub const ITEM_BODY_LIMIT: usize = 64 * 1024;

pub const SYNC_BODY_LIMIT: usize = 2 * 1024 * 1024;

pub const WS_MAX_MESSAGE_BYTES: usize = 256 * 1024;

pub struct RouterOptions {
    pub rate_limits: RateLimits,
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

pub fn build_router(state: AppState, opts: RouterOptions) -> Router {
    let api = Router::new()
        .route(
            "/api/items",
            get(handlers::get_items)
                .post(handlers::create_item)
                .layer(DefaultBodyLimit::max(ITEM_BODY_LIMIT)),
        )
        .route(
            "/api/items/{id}",
            post(handlers::update_item)
                .delete(handlers::delete_item)
                .layer(DefaultBodyLimit::max(ITEM_BODY_LIMIT)),
        )
        .route("/api/lists", get(handlers::get_lists).post(handlers::create_list))
        .route(
            "/api/sync",
            post(handlers::sync_mutations).layer(DefaultBodyLimit::max(SYNC_BODY_LIMIT)),
        )
        .route("/api/ws", get(handlers::websocket_handler))
        .route(
            "/api/lists/{list_id}/tokens",
            post(handlers::create_list_token).get(handlers::list_list_tokens),
        )
        .route(
            "/api/lists/{list_id}/tokens/{token_id}",
            delete(handlers::revoke_list_token_by_id),
        )
        .route(
            "/api/lists/{list_id}/tokens/authorized",
            post(handlers::create_list_token_authenticated),
        )
        .route("/api/tokens/revoke", delete(handlers::revoke_list_token))
        .route("/api/tokens/info", get(handlers::get_token_info))
        .route("/health", get(|| async { "OK" }))
        .route("/api/versions", get(handlers::versions))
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

/// The path only; query strings are client-controlled and may carry secrets.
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
