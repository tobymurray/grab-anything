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

#[component]
fn ListCard(list: List, store: ItemStore, #[prop(into)] is_current: Signal<bool>) -> impl IntoView {
    let list_id = list.id;
    let list_name = list.name.clone();
    let list_name2 = list.name.clone();
    let is_default = list.is_default;
    // Accessible names for the card's action buttons, e.g. "Share Groceries".
    let share_label = format!("Share {}", list.name);
    let delete_label = format!("Delete {}", list.name);
    let confirm_yes_label = format!("Yes, delete {}", list.name);
    let confirm_no_label = format!("Cancel deleting {}", list.name);
    let list_href = format!("/list/{}", list_id);

    // Count items in this list
    let item_count = move || {
        store
            .items
            .with(|items| items.iter().filter(|item| item.list_id == list_id).count())
    };

    let share_state = RwSignal::new(0u8); // 0=idle 1=working 2=copied 3=error
    let delete_confirmation = RwSignal::new(false);
    let navigate = use_navigate();
    let navigate_link = navigate.clone();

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
            on:click=move |_| {
                if !delete_confirmation.get() {
                    store.switch_list(list_id);
                    navigate(&format!("/list/{}", list_id), Default::default());
                }
            }
        >
            <div class="list-card-content">
                // The title is a real link so the card is reachable and
                // operable from the keyboard; the surrounding div's click
                // handler remains as a larger pointer target.
                <h3>
                    <a
                        href=list_href
                        on:click=move |ev| {
                            // Handle the navigation ourselves so the card's
                            // click handler and the router do not both fire.
                            ev.prevent_default();
                            ev.stop_propagation();
                            if !delete_confirmation.get() {
                                store.switch_list(list_id);
                                navigate_link(&format!("/list/{}", list_id), Default::default());
                            }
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
                        if share_state.get() == 1 { return; }
                        share_state.set(1);
                        store.mint_share_token(list_id, move |result| {
                            match result {
                                Ok(token) => {
                                    let origin = web_sys::window()
                                        .and_then(|w| w.location().origin().ok())
                                        .unwrap_or_default();
                                    let join_url = format!("{}/join/{}", origin, token);
                                    if let Some(window) = web_sys::window() {
                                        let clipboard = window.navigator().clipboard();
                                        let promise = clipboard.write_text(&join_url);
                                        leptos::task::spawn_local(async move {
                                            let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
                                            share_state.set(2);
                                            gloo_timers::future::TimeoutFuture::new(2_000).await;
                                            share_state.set(0);
                                        });
                                    } else {
                                        share_state.set(2);
                                    }
                                }
                                Err(_) => {
                                    share_state.set(3);
                                    leptos::task::spawn_local(async move {
                                        gloo_timers::future::TimeoutFuture::new(2_000).await;
                                        share_state.set(0);
                                    });
                                }
                            }
                        });
                    }
                >
                    {move || match share_state.get() {
                        1 => "Sharing...",
                        2 => "Copied!",
                        3 => "Error",
                        _ => "Share",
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
