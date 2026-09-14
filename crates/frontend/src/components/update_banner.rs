use crate::store::ItemStore;
use leptos::prelude::*;

/// Shown when the server speaks a newer protocol than this build; the app reloads itself
/// once, and this stays up if that was not enough.
#[component]
pub fn UpdateBanner(store: ItemStore) -> impl IntoView {
    let newer = store.newer_server_protocol();
    view! {
        <div class="update-banner" class:visible=move || newer.get().is_some() role="status">
            <span class="update-banner-text">"A newer version of Grab Anything is available. Reload to keep syncing."</span>
            <button
                type="button"
                class="update-banner-btn"
                on:click=move |_| {
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().reload();
                    }
                }
            >
                "Reload"
            </button>
        </div>
    }
}
