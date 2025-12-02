use leptos::prelude::{ElementChild, For, Get, OnAttribute, Set};
use leptos::reactive::spawn_local;
use leptos::{prelude::RwSignal, *};
use shared::Item;
use uuid::Uuid;

use crate::storage::{delete_item, get_all_items, open_db, put_item};

#[component]
pub fn GroceryList() -> impl IntoView {
    let items: RwSignal<Vec<Item>> = RwSignal::new(vec![]);

    // Load database and items on mount
    spawn_local({
        let items = items.clone();
        async move {
            let db = open_db().await.unwrap();
            let loaded_items = get_all_items(&db).await.unwrap();
            items.set(loaded_items);
        }
    });

    let add_item = {
        let items = items.clone();
        move |_| {
            // Generate the new item
            let mut current = items.get().to_vec();
            let new_item = Item::new(format!("Item {}", current.len() + 1), 1);
            current.push(new_item.clone());
            items.set(current);

            // Spawn async task to save it in IndexedDB
            spawn_local({
                let new_item = new_item.clone();
                async move {
                    let db = open_db().await.unwrap();
                    put_item(&db, &new_item).await.unwrap();
                }
            });
        }
    };

    fn remove_item(items: RwSignal<Vec<Item>>, item_id: Uuid) {
        // Remove from signal
        let mut current = items.get().to_vec();
        current.retain(|i| i.id != item_id);
        items.set(current);

        // Remove from IndexedDB asynchronously
        spawn_local(async move {
            let db = open_db().await.unwrap();
            delete_item(&db, item_id).await.unwrap();
        });
    }

    view! {
        <div>
            <h2>"Grocery List"</h2>
            <button on:click=add_item>"Add Item"</button>
            <ul>
                <For
                    each=move || items.get()
                    key=|item| item.id
                    children=move |item| {
                        let items = items.clone();
                        let item_id = item.id;
                        let item_name = item.name.clone(); // clone name too
                        view! {
                            <li>
                                {item_name}
                                <button on:click=move |_| remove_item(items.clone(), item_id)>"Delete"</button>
                            </li>
                        }
                    }
                />
            </ul>
        </div>
    }
}
