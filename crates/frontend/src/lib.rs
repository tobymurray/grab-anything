mod components;
mod models;
mod store;
mod sync_service;
mod ws_service;
pub mod db_service;
pub mod config;
mod app_config;

const ESCAPE_KEY: u32 = 27;
const ENTER_KEY: u32 = 13;

pub use components::item_list_view::ItemListView;
pub use config::AppConfig;

// Re-export shared types for convenience
pub use shared::ItemMutation;