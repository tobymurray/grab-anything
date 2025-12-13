use crate::{
    AppConfig, ENTER_KEY, app_config::FrontendConfig, components::item_view::ItemView,
    db_service::DbService, models::Mode, store::ItemStore, sync_service::SyncService,
};
use leptos::prelude::*;
use shared::Item;

#[component]
pub fn ItemListView(db: DbService) -> impl IntoView {
    // Log frontend configuration on startup
    FrontendConfig::get().log_config();

    // Create config with default settings
    let config = AppConfig::default();

    // Create sync service
    let sync = SyncService::new();

    // Create centralized store with db, sync, and config
    let store = ItemStore::new(db, sync, config);
    let (mode, set_mode) = signal(Mode::Active);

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

    // Filtered items
    let filtered_items = move || {
        let all_items = store.items().get();
        all_items
            .iter()
            .filter(|item| match mode.get() {
                Mode::All => true,
                Mode::Active => !item.completed,
                Mode::Completed => item.completed,
            })
            .cloned()
            .collect::<Vec<Item>>()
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
                    let all_items = store_clone.items().get();

                    // Get the item that was moved
                    if let Some(moved_item) = all_items.get(old_idx) {
                        // Calculate new position
                        let new_position = if new_idx == 0 {
                            // Moving to start
                            if let Some(first) = all_items.first() {
                                first.position - 1.0
                            } else {
                                1.0
                            }
                        } else if new_idx >= all_items.len() - 1 {
                            // Moving to end
                            if let Some(last) = all_items.last() {
                                last.position + 1.0
                            } else {
                                1.0
                            }
                        } else {
                            // Moving between items
                            let before = &all_items[new_idx - 1];
                            let after = &all_items[new_idx];
                            (before.position + after.position) / 2.0
                        };

                        store_clone.update_position(moved_item.id, new_position);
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
            <section class="todoapp">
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
                        <h1 style="margin: 0;">"Grocery List"</h1>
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
                                view! { <></> }.into_any()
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
