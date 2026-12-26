use leptos::prelude::*;
use leptos_router::{
    components::{Route, Router, Routes},
    path,
};

use crate::{
    components::{
        dashboard::Dashboard, error_banner::ErrorBanner, item_list_view::ItemListView, join_view::JoinView,
        undo_toast::UndoToast, update_banner::UpdateBanner,
    },
    config::AppConfig,
    db_service::DbService,
    store::ItemStore,
    sync_service::SyncService,
};

#[component]
pub fn App() -> impl IntoView {
    // Initialize services and store
    let db = DbService::new();
    let config = AppConfig::default();
    let sync = SyncService::new();
    let store = ItemStore::new(db, sync, config);

    view! {
        <UpdateBanner store=store />
        <ErrorBanner store=store />
        <Router>
            <Routes fallback=|| "Page not found.">
                <Route path=path!("/") view=move || view! { <Dashboard store=store /> } />
                <Route path=path!("/list/:id") view=move || view! { <ListViewRoute store=store /> } />
                <Route path=path!("/join") view=move || view! { <JoinView store=store /> } />
            </Routes>
        </Router>
        <UndoToast store=store />
    }
}

#[component]
fn ListViewRoute(store: ItemStore) -> impl IntoView {
    view! {
        <ItemListView store=store />
    }
}
