mod app_config;
mod components;
pub mod config;
pub mod db_service;
mod device_id;
mod list_tokens;
mod models;
mod store;
mod sync_service;
mod ws_service;

const ESCAPE_KEY: u32 = 27;
const ENTER_KEY: u32 = 13;

/// Log a debug message to the browser console.
/// Compiled out entirely in release builds (`debug_assertions` disabled),
/// so zero runtime cost in production WASM.
#[cfg(debug_assertions)]
#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        ::leptos::logging::debug_log!($($arg)*)
    };
}

#[cfg(not(debug_assertions))]
#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {};
}

pub use components::app::App;
pub use components::dashboard::Dashboard;
pub use components::item_list_view::ItemListView;
pub use config::AppConfig;

// Re-export shared types for convenience
pub use shared::Mutation;
