use leptos::prelude::*;

use crate::store::ItemStore;

#[component]
pub fn ErrorBanner(store: ItemStore) -> impl IntoView {
    let failed = move || store.failed_mutations().get();
    let has_failures = move || !failed().is_empty();

    // Deduplicate error messages so a batch of the same error shows one line.
    let error_messages = move || {
        let mut msgs: Vec<String> = failed()
            .iter()
            .map(|(_, e)| e.user_message())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        msgs.sort();
        msgs
    };

    let mutation_count = move || failed().len();

    view! {
        <div
            class="error-banner"
            role="alert"
            class:visible=has_failures
        >
            <span class="error-banner-icon" aria-hidden="true">"⚠️"</span>
            <span class="error-banner-body">
                <strong>
                    {move || {
                        let n = mutation_count();
                        if n == 1 { "1 change failed to sync".to_string() }
                        else { format!("{} changes failed to sync", n) }
                    }}
                </strong>
                {move || error_messages().into_iter().map(|msg| view! {
                    <span class="error-banner-detail">{msg}</span>
                }).collect_view()}
            </span>
            <div class="error-banner-actions">
                <button
                    type="button"
                    class="error-banner-btn error-banner-btn-retry"
                    on:click=move |_| store.retry_failed_mutations()
                >
                    "Retry"
                </button>
                <button
                    type="button"
                    class="error-banner-btn error-banner-btn-dismiss"
                    on:click=move |_| store.clear_failed_mutations()
                >
                    "Dismiss"
                </button>
            </div>
        </div>
    }
}
