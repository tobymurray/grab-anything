mod components;
mod models;
mod routes;

const STORAGE_KEY: &str = "todos-leptos";

const ESCAPE_KEY: u32 = 27;
const ENTER_KEY: u32 = 13;

pub use components::item_list_view::ItemListView;
