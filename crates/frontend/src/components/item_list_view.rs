use crate::{
    ENTER_KEY, components::item_view::ItemView, db_service::DbService, models::Mode,
    store::ItemStore, sync_service::SyncService,
};
use leptos::prelude::*;
use shared::Item;

#[component]
pub fn ItemListView(db: DbService) -> impl IntoView {
    // Create sync service
    let sync = SyncService::new();

    // Create centralized store with both db and sync
    let store = ItemStore::new(db, sync);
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
                <header class="header">
                    <h1>"Grocery List"</h1>
                    <input
                        placeholder="Grab anything?"
                        node_ref=input_ref
                        on:keydown=on_key
                        autofocus
                    />
                </header>
                <section class="main" class:hidden=move || items_signal.get().is_empty()>
                    <ul class="todo-list">
                        <For
                            each=move || filtered_items().into_iter().enumerate()
                            key=|(_, item)| item.id
                            children=move |(index, item): (usize, Item)| view! {
                                <ItemView item=item store=store index=index />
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
