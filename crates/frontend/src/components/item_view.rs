use crate::{ENTER_KEY, ESCAPE_KEY, store::ItemStore};
use leptos::prelude::*;
use shared::Item;
use wasm_bindgen::JsCast;

#[component]
pub fn ItemView(item: Item, store: ItemStore) -> impl IntoView {
    let (title, set_title) = signal(item.title.clone());
    let (completed, set_completed) = signal(item.completed);
    let (editing, set_editing) = signal(false);
    let id = item.id;

    let save = move |value: &str| {
        let value = value.trim();
        if value.is_empty() {
            store.delete_item(id);
        } else {
            set_title.set(value.to_string());
            store.update_title(id, value.to_string());
        }
        set_editing.set(false);
    };

    let save = StoredValue::new(save);

    // SortableJS handles all drag-and-drop, no manual handlers needed

    view! {
        <li
            class="item"
            class:editing=move || editing.get()
            class:completed=move || completed.get()
            data-id=id.to_string()
        >
            <div class="view">
                <span class="drag-handle">"☰"</span>
                <input
                    type="checkbox"
                    class="toggle"
                    prop:checked=move || completed.get()
                    on:change=move |_| {
                        set_completed.update(|v| *v = !*v);
                        store.toggle_complete(id);
                    }
                />
                <label on:dblclick=move |_| set_editing.set(true)>{move || title.get()}</label>
                <button class="destroy" on:click=move |_| store.delete_item(id) />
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
                        if key == ENTER_KEY {
                            let input: web_sys::HtmlInputElement =
                                ev.target().unwrap().unchecked_into();
                            save.with_value(|save| save(&input.value()));
                        } else if key == ESCAPE_KEY {
                            set_editing.set(false);
                        }
                    }
                />
            </Show>
        </li>
    }
}
