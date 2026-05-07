use crate::{ENTER_KEY, app_config::FrontendConfig, components::item_view::ItemView, models::Mode, store::ItemStore};
use leptos::prelude::*;
use leptos_router::hooks::{use_navigate, use_params_map};
use shared::{Item, calculate_reorder_position};
use uuid::Uuid;

#[component]
pub fn ItemListView(store: ItemStore) -> impl IntoView {
    // Get list_id from route params
    let params = use_params_map();
    let list_id = move || {
        params.with(|p| {
            p.get("id")
                .and_then(|id| Uuid::parse_str(id.as_str()).ok())
                .unwrap_or_else(|| store.get_current_list_id())
        })
    };

    let (mode, set_mode) = signal(Mode::Active);
    let navigate = use_navigate();

    // Input ref
    let input_ref = NodeRef::<leptos::html::Input>::new();

    // Todo list ref for SortableJS
    let todo_list_ref = NodeRef::<leptos::html::Ul>::new();

    // Add item handler
    let on_key = move |ev: web_sys::KeyboardEvent| {
        if ev.key_code() == ENTER_KEY
            && let Some(input) = input_ref.get()
        {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                store.add_item(title);
                input.set_value("");
            }
        }
    };

    let on_submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default(); // Prevent actual form submission
        if let Some(input) = input_ref.get() {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                store.add_item(title);
                input.set_value("");
            }
        }
    };

    // Handle iOS "Done" button (blur event)
    let on_blur = move |_ev: web_sys::FocusEvent| {
        if let Some(input) = input_ref.get() {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                store.add_item(title);
                input.set_value("");
            }
        }
    };

    // Filtered items for the current list
    let filtered_items = move || {
        let all_items = store.items().get();
        let current_list_id = list_id();
        all_items
            .iter()
            .filter(|item| item.list_id == current_list_id)
            .filter(|item| match mode.get() {
                Mode::All => true,
                Mode::Active => !item.completed,
                Mode::Completed => item.completed,
            })
            .cloned()
            .collect::<Vec<Item>>()
    };

    // Get current list name
    let list_name = move || {
        let current_list_id = list_id();
        store.lists.with(|lists| {
            lists
                .iter()
                .find(|l| l.id == current_list_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "List".to_string())
        })
    };

    let items_signal = store.items();

    // Initialize SortableJS when the list is mounted
    Effect::new(move || {
        if let Some(list_element) = todo_list_ref.get() {
            use wasm_bindgen::prelude::*;

            #[wasm_bindgen]
            extern "C" {
                #[wasm_bindgen(js_namespace = window, js_name = Sortable)]
                type Sortable;

                #[wasm_bindgen(constructor, js_namespace = window)]
                fn new(element: &web_sys::Element, options: &JsValue) -> Sortable;
            }

            let options = js_sys::Object::new();

            // Handle selector - only drag from the drag handle
            js_sys::Reflect::set(&options, &"handle".into(), &".drag-handle".into()).unwrap();

            // Animation
            js_sys::Reflect::set(&options, &"animation".into(), &150.into()).unwrap();

            // Ghost class for dragging
            js_sys::Reflect::set(&options, &"ghostClass".into(), &"sortable-ghost".into()).unwrap();

            // Drag class
            js_sys::Reflect::set(&options, &"dragClass".into(), &"sortable-drag".into()).unwrap();

            // On end callback
            let store_clone = store;
            // Both list_id and mode are Copy (all their captures are Leptos
            // signals / ItemStore, which are Copy).
            let list_id_for_drag = list_id;
            let mode_for_drag = mode;
            let on_end = Closure::<dyn Fn(JsValue)>::new(move |evt: JsValue| {
                let old_index = js_sys::Reflect::get(&evt, &"oldIndex".into())
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|f| f as usize);

                let new_index = js_sys::Reflect::get(&evt, &"newIndex".into())
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|f| f as usize);

                if let (Some(old_idx), Some(new_idx)) = (old_index, new_index)
                    && old_idx != new_idx
                {
                    // Build the exact same item slice SortableJS is operating
                    // on: filtered to the current list and current display mode,
                    // sorted by position to match DOM order. Using the full
                    // unfiltered item list would cause old_idx / new_idx to
                    // reference items from other lists.
                    let current_list_id = list_id_for_drag();
                    let current_mode = mode_for_drag.get();
                    let mut list_items: Vec<Item> = store_clone
                        .items()
                        .get()
                        .into_iter()
                        .filter(|i| i.list_id == current_list_id)
                        .filter(|i| match current_mode {
                            Mode::All => true,
                            Mode::Active => !i.completed,
                            Mode::Completed => i.completed,
                        })
                        .collect();
                    list_items.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap_or(std::cmp::Ordering::Equal));

                    if let Some((item_id, new_position)) = calculate_reorder_position(&list_items, old_idx, new_idx) {
                        store_clone.update_position(item_id, new_position);
                    }
                }
            });

            js_sys::Reflect::set(&options, &"onEnd".into(), on_end.as_ref()).unwrap();

            // Store the closure so it doesn't get dropped
            on_end.forget();

            // Initialize Sortable
            let _ = Sortable::new(&list_element, &options);
        }
    });

    view! {
        <main>
            <section
                class="todoapp"
                data-ws-state=move || {
                    if store.ws_authenticated_signal().get() { "authenticated" }
                    else if store.ws_connected_signal().get() { "connected" }
                    else { "disconnected" }
                }
            >
                // Offline indicator banner
                <div
                    class="offline-banner"
                    class:visible=move || !store.is_online().get()
                >
                    <span class="offline-icon">"📡"</span>
                    <span class="offline-text">
                        "Offline - changes will sync when reconnected"
                    </span>
                </div>

                <header class="header">
                    <div style="display: flex; justify-content: space-between; align-items: center; margin-bottom: 10px;">
                        <div style="display: flex; align-items: center; gap: 10px;">
                            <button
                                style="padding: 5px 10px; font-size: 14px; cursor: pointer; border-radius: 4px; border: 1px solid #ddd;"
                                on:click=move |_| {
                                    navigate("/", Default::default());
                                }
                            >
                                "← Back"
                            </button>
                            <h1 style="margin: 0;">{list_name}</h1>
                        </div>
                        {move || {
                            let frontend_config = FrontendConfig::get();
                            if frontend_config.environment == "development" {
                                view! {
                                    <button
                                        style="padding: 5px 10px; font-size: 12px; cursor: pointer; border-radius: 4px; border: 1px solid #ddd;"
                                        on:click=move |_| {
                                            let was_enabled = store.config().enable_server_sync.get();
                                            store.config().toggle_server_sync();
                                            // If we just turned sync ON, trigger an immediate sync
                                            if !was_enabled {
                                                store.trigger_sync();
                                            }
                                        }
                                    >
                                        {move || if store.config().enable_server_sync.get() {
                                            "🔄 Sync: ON"
                                        } else {
                                            "⏸️ Sync: OFF"
                                        }}
                                    </button>
                                }.into_any()
                            } else {
                                ().into_any()
                            }
                        }}
                    </div>
                    <form on:submit=on_submit>
                        <input
                            placeholder="Grab anything?"
                            node_ref=input_ref
                            on:keydown=on_key
                            on:blur=on_blur
                            autofocus
                        />
                    </form>
                </header>
                <section class="main" class:hidden=move || items_signal.get().is_empty()>
                    <ul class="todo-list" node_ref=todo_list_ref>
                        <For
                            each=filtered_items
                            key=|item| item.id
                            children=move |item| view! {
                                <ItemView item=item store=store />
                            }
                        />
                    </ul>
                </section>
                <footer class="footer" class:hidden=move || items_signal.get().is_empty()>
                    <span class="item-count">
                        <strong>{move || items_signal.get().iter().filter(|i| !i.completed).count()}</strong>
                        " item(s) left"
                    </span>
                    <ul class="filters">
                        <li>
                            <a
                                href="#/"
                                class:selected=move || mode.get() == Mode::All
                                on:click=move |_| set_mode.set(Mode::All)
                            >
                                "All"
                            </a>
                        </li>
                        <li>
                            <a
                                href="#/active"
                                class:selected=move || mode.get() == Mode::Active
                                on:click=move |_| set_mode.set(Mode::Active)
                            >
                                "Active"
                            </a>
                        </li>
                        <li>
                            <a
                                href="#/completed"
                                class:selected=move || mode.get() == Mode::Completed
                                on:click=move |_| set_mode.set(Mode::Completed)
                            >
                                "Completed"
                            </a>
                        </li>
                    </ul>
                </footer>
            </section>
        </main>
    }
}
