use crate::{
    AppConfig, ENTER_KEY,
    app_config::FrontendConfig,
    components::{drop_zone::DropZone, item_view::ItemView},
    db_service::DbService,
    models::Mode,
    store::ItemStore,
    sync_service::SyncService,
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
    let (mode, set_mode) = signal(Mode::All);

    // Input ref
    let input_ref = NodeRef::<leptos::html::Input>::new();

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
                    </div>
                    <input
                        placeholder="Grab anything?"
                        node_ref=input_ref
                        on:keydown=on_key
                        autofocus
                    />
                </header>
                <section class="main" class:hidden=move || items_signal.get().is_empty()>
                    <ul class="todo-list">
                        {move || {
                            let items = filtered_items();

                            // Build a list with drop zones interspersed
                            let mut elements = vec![];

                            // Drop zone before first item
                            elements.push(view! {
                                <DropZone store=store before_id=None after_id=items.first().map(|i| i.id) />
                            }.into_any());

                            // Items with drop zones after each
                            for (idx, item) in items.iter().enumerate() {
                                elements.push(view! {
                                    <ItemView item=item.clone() store=store />
                                }.into_any());

                                // Drop zone after this item (before next item)
                                let after_id = items.get(idx + 1).map(|i| i.id);
                                elements.push(view! {
                                    <DropZone store=store before_id=Some(item.id) after_id=after_id />
                                }.into_any());
                            }

                            elements
                        }}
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
                    <button
                        class="clear-completed"
                        class:hidden=move || items_signal.get().iter().all(|i| !i.completed)
                        on:click=move |_| store.delete_completed()
                    >
                        "Clear completed"
                    </button>
                </footer>
            </section>
        </main>
    }
}
