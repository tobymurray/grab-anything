mod app_config;
mod components;
pub mod config;
pub mod db_service;
mod models;
mod store;
mod sync_service;
mod ws_service;

const ESCAPE_KEY: u32 = 27;
const ENTER_KEY: u32 = 13;

pub use components::item_list_view::ItemListView;
pub use config::AppConfig;

// Re-export shared types for convenience
pub use shared::ItemMutation;
