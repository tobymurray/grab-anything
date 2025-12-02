use leptos::prelude::{ElementChild, For, Get, OnAttribute, Set};
use leptos::reactive::spawn_local;
use leptos::{prelude::RwSignal, *};
use shared::Item;

use crate::storage::{get_all_items, open_db, put_item};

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
            let new_item = Item {
                id: current.len() as u64 + 1,
                name: format!("Item {}", current.len() + 1),
                completed: false,
                quantity: 1,
            };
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

    view! {
        <div>
            <h2>"Grocery List"</h2>
            <button on:click=add_item>"Add Item"</button>
            <ul>
                <For
                    each=move || items.get()
                    key=|item| item.id
                    children=move |item| view! { <li>{item.name}</li> }
                />
            </ul>
        </div>
    }
}
