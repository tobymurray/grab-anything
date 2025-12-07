use crate::{
    item_view::ItemView, models::{Items, Mode}, routes::route
};
use leptos::{ev, html::Input, prelude::*};
use shared::Item;
use uuid::Uuid;
use web_sys::KeyboardEvent;

mod item_view;
mod models;
mod routes;

const STORAGE_KEY: &str = "todos-leptos";

#[derive(Clone)]
pub struct Todo {
    pub id: Uuid,
    pub title: RwSignal<String>,
    pub completed: RwSignal<bool>,
}

impl Todo {
    pub fn from_data(data: Item) -> Self {
        Self {
            id: data.id,
            title: RwSignal::new(data.title),
            completed: RwSignal::new(data.completed),
        }
    }

    pub fn to_data(&self) -> Item {
        Item {
            id: self.id,
            title: self.title.get(),
            completed: self.completed.get(),
        }
    }

    pub fn toggle(&self) {
        self.completed.update(|c| *c = !*c);
    }
}

const ESCAPE_KEY: u32 = 27;
const ENTER_KEY: u32 = 13;

#[component]
pub fn GroceryList() -> impl IntoView {
    let (items, set_items) = signal(Items::default());
    provide_context(set_items);

    let (mode, set_mode) = signal(Mode::Active);

    window_event_listener(ev::hashchange, move |_| {
        let new_mode = location_hash().map(|hash| route(&hash)).unwrap_or_default();
        set_mode.set(new_mode);
    });

    let input_ref = NodeRef::<Input>::new();
    let add_todo = move |ev: KeyboardEvent| {
        let input = input_ref.get().unwrap();
        ev.stop_propagation();
        if ev.key_code() == ENTER_KEY {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                set_items.update(|t| {
                    t.add(Item {
                        id: Uuid::new_v4(),
                        title: title.clone(),
                        completed: false,
                    })
                });
                input.set_value("");
            }
        }
    };

    let filtered_items = move || {
        let all_items = items.get();
        all_items
            .0
            .iter()
            .filter(|td| match mode.get() {
                Mode::All => true,
                Mode::Active => !td.completed,
                Mode::Completed => td.completed,
            })
            .cloned()
            .collect::<Vec<_>>()
    };

    // Save to localStorage
    Effect::new(move |_| {
        if let Ok(Some(storage)) = window().local_storage() {
            let json = serde_json::to_string(&items.get()).expect("couldn't serialize Items");
            if storage.set_item(STORAGE_KEY, &json).is_err() {
                leptos::logging::error!("error while trying to set item in localStorage");
            }
        }
    });

    Effect::new(move |_| {
        if let Some(input) = input_ref.get() {
            let _ = input.focus();
        }
    });

    view! {
        <main>
            <section class="todoapp">
                <header class="header">
                    <h1>"Grocery List"</h1>
                    <input
                        class="new-todo"
                        placeholder="Grab anything?"
                        autofocus
                        on:keydown=add_todo
                        node_ref=input_ref
                    />
                </header>
                <section class="main" class:hidden=move || items.get().is_empty()>
                    <ul class="todo-list">
                        <For each=filtered_items key=|todo| todo.id let:todo>
                            <ItemView todo=todo set_items=set_items.clone()/>
                        </For>
                    </ul>
                </section>
                <footer class="footer" class:hidden=move || items.get().is_empty()>
                    <span class="todo-count">
                        <strong>{move || items.get().remaining().to_string()}</strong>
                        {move || if items.get().remaining() == 1 { " item" } else { " items" }}
                        " left"
                    </span>
                    <ul class="filters">
                        <li>
                            <a href="#/" class:selected=move || mode.get() == Mode::All>"All"</a>
                        </li>
                        <li>
                            <a href="#/active" class:selected=move || mode.get() == Mode::Active>"Active"</a>
                        </li>
                        <li>
                            <a href="#/completed" class:selected=move || mode.get() == Mode::Completed>"Completed"</a>
                        </li>
                    </ul>
                    <button
                        class="clear-completed hidden"
                        class:hidden=move || items.get().completed() == 0
                        on:click=move |_| set_items.update(|t| t.clear_completed())
                    >
                        "Clear completed"
                    </button>
                </footer>
            </section>
            <footer class="info">
                <p>"Double-click to edit a todo"</p>
            </footer>
        </main>
    }
}
