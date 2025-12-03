use leptos::prelude::{Effect, ElementChild, For, Get, OnAttribute, Set, Show};
use leptos::reactive::spawn_local;
use leptos::{prelude::RwSignal, *};
use shared::Item;

use crate::storage::{db, delete_item, get_all_items, init_db, put_item};

#[component]
pub fn GroceryList() -> impl IntoView {
    // Shared reactive state
    let items: RwSignal<Vec<Item>> = RwSignal::new(vec![]);
    let loading: RwSignal<bool> = RwSignal::new(true);

    // Load items asynchronously
    spawn_local({
        let items = items.clone();
        let loading = loading.clone();
        async move {
            init_db().await.unwrap(); // initialize DB first
            let database = db(); // safe now
            match get_all_items(&database).await {
                Ok(loaded_items) => items.set(loaded_items),
                Err(err) => {
                    web_sys::console::error_1(&format!("Failed to load items: {err:?}").into())
                }
            }
            loading.set(false);
        }
    });

    // Add a new item
    let add_item = {
        let items = items.clone();
        move |_| {
            let mut current = items.get().to_vec();
            let new_item = Item::new(format!("Item {}", current.len() + 1), 1);
            current.push(new_item.clone());
            items.set(current);

            // Persist in background
            spawn_local({
                let new_item = new_item.clone();
                async move {
                    let database = db();
                    if let Err(err) = put_item(&database, &new_item).await {
                        web_sys::console::error_1(&format!("Failed to save item: {err:?}").into());
                    }
                }
            });
        }
    };

    view! {
        <div>
            <h2>"Grocery List"</h2>

            <Show
                when=move || !loading.get()
                fallback=|| view! { <p>"Loading..."</p> }
            >
                <>
                    <button on:click=add_item>"Add Item"</button>
                    <ul>
                        <For
                            each=move || items.get()
                            key=|item| item.id
                            children=move |item| {
                                let items = items.clone();
                                let item_id = item.id;
                                let item_name = item.name.clone();

                                // Inline remove_item closure
                                let remove_item = move |_| {
                                    let mut current = items.get().to_vec();
                                    current.retain(|i| i.id != item_id);
                                    items.set(current);

                                    spawn_local(async move {
                                        let database = db();
                                        if let Err(err) = delete_item(&database, item_id).await {
                                            web_sys::console::error_1(
                                                &format!("Failed to delete item: {err:?}").into(),
                                            );
                                        }
                                    });
                                };

                                view! {
                                    <li>
                                        {item_name}
                                        <button on:click=remove_item>"Delete"</button>
                                    </li>
                                }
                            }
                        />
                    </ul>
                </>
            </Show>
        </div>
    }
}
