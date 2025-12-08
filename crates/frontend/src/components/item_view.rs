use leptos::{prelude::*, task::spawn_local};
use shared::Item;
use uuid::Uuid;
use web_sys::wasm_bindgen::JsCast;

use crate::db_service::DbService;

#[component]
pub fn ItemView(
    item: Item,
    db: DbService,
    toggle_item: impl Fn(Uuid) + Clone + 'static + Send + Sync,
    delete_item: impl Fn(Uuid) + Clone + 'static + Send + Sync,
) -> impl IntoView {
    let (title, set_title) = signal(item.title.clone());
    let (completed, set_completed) = signal(item.completed);
    let (editing, set_editing) = signal(false);

    let save = {
        let db = db.clone();
        let delete_item = delete_item.clone();
        let id = item.id;
        move |value: &str| {
            let value = value.trim();
            if value.is_empty() {
                delete_item(id);
            } else {
                set_title.set(value.to_string());
                // Persist the title change to the database
                let updated_item = Item {
                    id,
                    title: value.to_string(),
                    completed: completed.get_untracked(),
                };
                let db = db.clone();
                spawn_local(async move {
                    let _ = db.update(updated_item);
                });
            }
            set_editing.set(false);
        }
    };

    // Store the save callback to make it cloneable and callable multiple times
    let save = StoredValue::new(save);

    view! {
        <li class="item"
            class:editing=move || editing.get()
            class:completed=move || completed.get()
        >
            <div class="view">
                <input
                    type="checkbox"
                    class="toggle"
                    prop:checked=move || completed.get()
                    on:change={
                        let db = db.clone();
                        let id = item.id;
                        move |_| {
                            set_completed.update(|v| *v = !*v);
                            toggle_item(id);
                            // Persist the completion toggle to the database
                            let updated_item = Item {
                                id,
                                title: title.get_untracked(),
                                completed: completed.get_untracked(),
                            };
                            let db = db.clone();
                            spawn_local(async move {
                                let _ = db.update(updated_item);
                            });
                        }
                    }
                />
                <label on:dblclick=move |_| set_editing.set(true)>
                    {move || title.get()}
                </label>
                <button class="destroy" on:click=move |_| delete_item(item.id) />
            </div>
            <Show when=move || editing.get()>
                <input
                    class="edit"
                    prop:value=move || title.get()
                    on:focusout=move |ev| {
                        let input: web_sys::HtmlInputElement = ev.target().unwrap().unchecked_into();
                        save.with_value(|save| save(&input.value()));
                    }
                    on:keyup=move |ev| {
                        let key = ev.key_code();
                        if key == 13 {
                            let input: web_sys::HtmlInputElement = ev.target().unwrap().unchecked_into();
                            save.with_value(|save| save(&input.value()));
                        } else if key == 27 {
                            set_editing.set(false);
                        }
                    }
                />
            </Show>
        </li>
    }
}
