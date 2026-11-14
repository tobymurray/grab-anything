use leptos::prelude::*;
use leptos_router::hooks::use_navigate;
use shared::List;
use uuid::Uuid;
use wasm_bindgen_futures;

use crate::store::ItemStore;

#[component]
pub fn Dashboard(store: ItemStore) -> impl IntoView {
    let lists = move || store.get_lists();
    let current_list_id = move || store.get_current_list_id();

    // New list name input
    let new_list_name = RwSignal::new(String::new());

    view! {
        <div class="dashboard">
            <header class="dashboard-header">
                <h1>"My Lists"</h1>
                <div class="create-list-form">
                    <input
                        type="text"
                        placeholder="New list name..."
                        aria-label="New list name"
                        prop:value=move || new_list_name.get()
                        on:input=move |ev| {
                            new_list_name.set(event_target_value(&ev));
                        }
                        on:keypress=move |ev| {
                            if ev.key() == "Enter" {
                                let name = new_list_name.get();
                                if !name.trim().is_empty() {
                                    create_list(store, name);
                                    new_list_name.set(String::new());
                                }
                            }
                        }
                    />
                    <button
                        type="button"
                        on:click=move |_| {
                            let name = new_list_name.get();
                            if !name.trim().is_empty() {
                                create_list(store, name);
                                new_list_name.set(String::new());
                            }
                        }
                    >
                        "Create List"
                    </button>
                </div>
            </header>

            <div class="list-grid">
                <For
                    each=lists
                    key=|list| list.id
                    children=move |list| {
                        let list_id = list.id;
                        let is_current = Memo::new(move |_| list_id == current_list_id());
                        view! {
                            <ListCard
                                list=list
                                store=store
                                is_current=is_current
                            />
                        }
                    }
                />
            </div>
        </div>
    }
}

/// The dashboard's one-click share link is a write link that expires after a week; the
/// list's Access panel offers other permissions and lifetimes.
const QUICK_SHARE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShareState {
    Idle,
    Working,
    Copied,
    Error,
}

#[component]
fn ListCard(list: List, store: ItemStore, #[prop(into)] is_current: Signal<bool>) -> impl IntoView {
    let list_id = list.id;
    let list_name = list.name.clone();
    let list_name2 = list.name.clone();
    let is_default = list.is_default;
    let share_label = format!("Share {}", list.name);
    let delete_label = format!("Delete {}", list.name);
    let confirm_yes_label = format!("Yes, delete {}", list.name);
    let confirm_no_label = format!("Cancel deleting {}", list.name);
    let list_href = format!("/list/{}", list_id);

    let item_count = move || {
        store
            .items
            .with(|items| items.iter().filter(|item| item.list_id == list_id).count())
    };

    let share_state = RwSignal::new(ShareState::Idle);
    let delete_confirmation = RwSignal::new(false);
    let navigate = use_navigate();
    let open_list = move || {
        if !delete_confirmation.get() {
            store.switch_list(list_id);
            navigate(&format!("/list/{}", list_id), Default::default());
        }
    };
    let open_list_from_title = open_list.clone();

    let card_class = move || {
        if is_current.get() {
            "list-card current"
        } else {
            "list-card"
        }
    };

    view! {
        <div
            class=card_class
            on:click=move |_| open_list()
        >
            <div class="list-card-content">
                <h3>
                    <a
                        href=list_href
                        on:click=move |ev| {
                            ev.prevent_default();
                            ev.stop_propagation();
                            open_list_from_title();
                        }
                    >
                        {list_name.clone()}
                    </a>
                </h3>
                <p class="item-count">
                    {move || {
                        let count = item_count();
                        if count == 1 {
                            "1 item".to_string()
                        } else {
                            format!("{} items", count)
                        }
                    }}
                </p>
                {is_default.then(|| view! {
                    <span class="default-badge">"Default"</span>
                })}
                <button
                    type="button"
                    class="share-button"
                    aria-label=share_label
                    on:click=move |ev| {
                        ev.stop_propagation();
                        if share_state.get() == ShareState::Working { return; }
                        share_state.set(ShareState::Working);
                        store.mint_share_token(list_id, "write", Some(QUICK_SHARE_TTL_MS), move |result| {
                            match result {
                                Ok(token) => {
                                    let origin = web_sys::window()
                                        .and_then(|w| w.location().origin().ok())
                                        .unwrap_or_default();
                                    let join_url = crate::components::join_view::join_url(&origin, &token);
                                    if let Some(window) = web_sys::window() {
                                        let clipboard = window.navigator().clipboard();
                                        let promise = clipboard.write_text(&join_url);
                                        leptos::task::spawn_local(async move {
                                            let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
                                            share_state.set(ShareState::Copied);
                                            gloo_timers::future::TimeoutFuture::new(2_000).await;
                                            share_state.set(ShareState::Idle);
                                        });
                                    } else {
                                        share_state.set(ShareState::Copied);
                                    }
                                }
                                Err(_) => {
                                    share_state.set(ShareState::Error);
                                    leptos::task::spawn_local(async move {
                                        gloo_timers::future::TimeoutFuture::new(2_000).await;
                                        share_state.set(ShareState::Idle);
                                    });
                                }
                            }
                        });
                    }
                >
                    {move || match share_state.get() {
                        ShareState::Working => "Sharing...",
                        ShareState::Copied => "Copied!",
                        ShareState::Error => "Error",
                        ShareState::Idle => "Share",
                    }}
                </button>
            </div>

            {(!is_default).then(|| view! {
                <div class="list-card-actions">
                    <Show
                        when=move || delete_confirmation.get()
                        fallback=move || view! {
                            <button
                                type="button"
                                class="delete-button"
                                aria-label=delete_label.clone()
                                on:click=move |ev| {
                                    ev.stop_propagation();
                                    delete_confirmation.set(true);
                                }
                            >
                                "Delete"
                            </button>
                        }
                    >
                        <div class="confirm-delete" role="group" aria-label="Confirm delete">
                            <span>"Delete " {list_name2.clone()} " and all items?"</span>
                            <button
                                type="button"
                                class="confirm-yes"
                                aria-label=confirm_yes_label.clone()
                                on:click=move |ev| {
                                    ev.stop_propagation();
                                    delete_list(store, list_id);
                                }
                            >
                                "Yes"
                            </button>
                            <button
                                type="button"
                                class="confirm-no"
                                aria-label=confirm_no_label.clone()
                                on:click=move |ev| {
                                    ev.stop_propagation();
                                    delete_confirmation.set(false);
                                }
                            >
                                "Cancel"
                            </button>
                        </div>
                    </Show>
                </div>
            })}
        </div>
    }
}

// Helper functions
fn create_list(store: ItemStore, name: String) {
    store.create_list(name);
}

fn delete_list(store: ItemStore, list_id: Uuid) {
    store.delete_list(list_id);
}
