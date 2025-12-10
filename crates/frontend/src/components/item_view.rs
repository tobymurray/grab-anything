use crate::{ENTER_KEY, ESCAPE_KEY, store::ItemStore};
use leptos::prelude::*;
use shared::Item;
use web_sys::wasm_bindgen::JsCast;

#[component]
pub fn ItemView(
    item: Item,
    store: ItemStore,
) -> impl IntoView {
    let (title, set_title) = signal(item.title.clone());
    let (completed, set_completed) = signal(item.completed);
    let (editing, set_editing) = signal(false);
    let (dragging, set_dragging) = signal(false);
    let (drag_over, set_drag_over) = signal(false);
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

    // Drag handlers
    let on_dragstart = move |ev: web_sys::DragEvent| {
        set_dragging.set(true);
        if let Some(dt) = ev.data_transfer() {
            let _ = dt.set_data("text/plain", &id.to_string());
            dt.set_effect_allowed("move");
        }
    };

    let on_dragend = move |_ev: web_sys::DragEvent| {
        set_dragging.set(false);
    };

    let on_dragover = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        if let Some(dt) = ev.data_transfer() {
            dt.set_drop_effect("move");
        }
        set_drag_over.set(true);
    };

    let on_dragleave = move |_ev: web_sys::DragEvent| {
        set_drag_over.set(false);
    };

    let on_drop = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        ev.stop_propagation();
        set_drag_over.set(false);

        if let Some(dt) = ev.data_transfer() {
            if let Ok(dragged_id) = dt.get_data("text/plain") {
                if let Ok(dragged_uuid) = dragged_id.parse::<uuid::Uuid>() {
                    if dragged_uuid != id {
                        // Drop after this item by finding the position between this item and the next
                        store.reorder_after(dragged_uuid, id);
                    }
                }
            }
        }
    };

    view! {
        <li
            class="item"
            class:editing=move || editing.get()
            class:completed=move || completed.get()
            class:dragging=move || dragging.get()
            class:drag-over=move || drag_over.get()
            draggable="true"
            data-id=id.to_string()
            on:dragstart=on_dragstart
            on:dragend=on_dragend
            on:dragover=on_dragover
            on:dragleave=on_dragleave
            on:drop=on_drop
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
