use crate::{components::item_view::ItemView, db_service::DbService};
use leptos::prelude::*;
use shared::Item;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    All,
    Active,
    Completed,
}

#[component]
pub fn ItemListView(db: DbService) -> impl IntoView {
    // Signals
    let (items, set_items) = signal::<Vec<Item>>(Vec::new());
    let (mode, set_mode) = signal(Mode::All);

    // Load initial items from DB
    db.load_all({
        let set_items = set_items.clone();
        move |loaded| set_items.set(loaded)
    });

    // Input ref
    let input_ref = NodeRef::<leptos::html::Input>::new();

    // Add item handler
    let add_item = {
        let set_items = set_items.clone();
        let db = db.clone();
        move |title: String| {
            let item = Item {
                id: Uuid::new_v4(),
                title,
                completed: false,
            };
            set_items.update(|list| list.insert(0, item.clone()));
            db.add(item);
        }
    };

    let on_key = move |ev: web_sys::KeyboardEvent| {
        if ev.key_code() == 13 {
            if let Some(input) = input_ref.get() {
                let title = input.value().trim().to_string();
                if !title.is_empty() {
                    add_item(title);
                    input.set_value("");
                }
            }
        }
    };

    // Toggle completed
    let toggle_item = {
        let set_items = set_items.clone();
        let db = db.clone();
        move |id: Uuid| {
            set_items.update(|list| {
                if let Some(item) = list.iter_mut().find(|i| i.id == id) {
                    item.completed = !item.completed;
                    db.update(item.clone());
                }
            });
        }
    };

    // Delete item
    let delete_item = {
        let set_items = set_items.clone();
        let db = db.clone();
        move |id: Uuid| {
            set_items.update(|list| list.retain(|i| i.id != id));
            db.delete(id);
        }
    };

    // Filtered items
    let filtered_items = move || {
        let all_items = items.get();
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

    // Clone for use in multiple closures
    let delete_item_for_list = delete_item.clone();
    let delete_item_for_clear = delete_item.clone();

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
                <section class="main" class:hidden=move || items.get().is_empty()>
                <ul class="todo-list">
                    <For
                        each=move || filtered_items()
                        key=|item| item.id
                        children=move |item: Item| view! {
                            <ItemView
                                item=item
                                db=db.clone()
                                toggle_item=toggle_item.clone()
                                delete_item=delete_item_for_list.clone()
                            />
                        }
                    />
                </ul>
                </section>
                <footer class="footer" class:hidden=move || items.get().is_empty()>
                    <span class="item-count">
                        <strong>{move || items.get().iter().filter(|i| !i.completed).count()}</strong>
                        " item(s) left"
                    </span>
                    <ul class="filters">
                        <li><a href="#/" class:selected=move || mode.get() == Mode::All on:click=move |_| set_mode.set(Mode::All)>"All"</a></li>
                        <li><a href="#/active" class:selected=move || mode.get() == Mode::Active on:click=move |_| set_mode.set(Mode::Active)>"Active"</a></li>
                        <li><a href="#/completed" class:selected=move || mode.get() == Mode::Completed on:click=move |_| set_mode.set(Mode::Completed)>"Completed"</a></li>
                    </ul>
                    <button
                        class="clear-completed"
                        class:hidden=move || items.get().iter().all(|i| !i.completed)
                        on:click=move |_| {
                            let completed_ids: Vec<Uuid> = items.get().iter().filter(|i| i.completed).map(|i| i.id).collect();
                            for id in completed_ids {
                                delete_item_for_clear(id);
                            }
                        }
                    >
                        "Clear completed"
                    </button>
                </footer>
            </section>
        </main>
    }
}
