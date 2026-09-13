use crate::{ENTER_KEY, ESCAPE_KEY, models::MoveDirection, store::ItemStore};
use leptos::prelude::*;
use shared::Item;
use uuid::Uuid;
use wasm_bindgen::JsCast;

#[component]
pub fn ItemView(
    item: Item,
    store: ItemStore,
    reordering: RwSignal<bool>,
    visible_ids: Memo<Vec<Uuid>>,
    on_move: UnsyncCallback<(Uuid, MoveDirection)>,
) -> impl IntoView {
    let (editing, set_editing) = signal(false);
    let id = item.id;
    let initial_title = item.title.clone();
    let title = Memo::new(move |_| {
        store
            .items()
            .with(|items| items.iter().find(|i| i.id == id).map(|i| i.title.clone()))
            .unwrap_or_else(|| initial_title.clone())
    });
    let completed = Memo::new(move |_| {
        store
            .items()
            .with(|items| items.iter().find(|i| i.id == id).map(|i| i.completed).unwrap_or(false))
    });

    let save = move |value: &str| {
        let value = value.trim();
        if value.is_empty() {
            store.delete_item(id);
        } else {
            store.update_title(id, value.to_string());
        }
        set_editing.set(false);
    };

    let save = StoredValue::new(save);
    let edit_already_closed = move || !editing.get_untracked();

    let position_info = move || visible_ids.with(|ids| ids.iter().position(|i| *i == id).map(|idx| (idx, ids.len())));
    let is_first = move || position_info().is_none_or(|(idx, _)| idx == 0);
    let is_last = move || position_info().is_none_or(|(idx, len)| idx + 1 >= len);

    let toggle_label = move || {
        if completed.get() {
            format!("Mark {} incomplete", title.get())
        } else {
            format!("Mark {} complete", title.get())
        }
    };

    view! {
        <li
            class="item"
            class:editing=move || editing.get()
            class:completed=move || completed.get()
            data-id=id.to_string()
        >
            <div class="view">
                <span class="drag-handle" aria-hidden="true">"☰"</span>
                <input
                    type="checkbox"
                    class="toggle"
                    aria-label=toggle_label
                    prop:checked=move || completed.get()
                    prop:disabled=move || reordering.get()
                    on:change=move |ev| {
                        let input: web_sys::HtmlInputElement = ev.target().unwrap().unchecked_into();
                        store.set_complete(id, input.checked());
                    }
                />
                <label on:dblclick=move |_| {
                    if !reordering.get() {
                        set_editing.set(true);
                    }
                }>
                    {move || title.get()}
                </label>
                <Show
                    when=move || reordering.get()
                    fallback=move || view! {
                        <button
                            type="button"
                            class="destroy"
                            aria-label=move || format!("Delete {}", title.get())
                            on:click=move |_| store.delete_item(id)
                        />
                    }
                >
                    <div class="reorder-controls">
                        <button
                            type="button"
                            class="move-up"
                            aria-label=move || format!("Move {} up", title.get())
                            disabled=is_first
                            on:click=move |_| on_move.run((id, MoveDirection::Up))
                        >
                            "▲"
                        </button>
                        <button
                            type="button"
                            class="move-down"
                            aria-label=move || format!("Move {} down", title.get())
                            disabled=is_last
                            on:click=move |_| on_move.run((id, MoveDirection::Down))
                        >
                            "▼"
                        </button>
                    </div>
                </Show>
            </div>
            <Show when=move || editing.get()>
                <input
                    class="edit"
                    aria-label=move || format!("Edit {}", title.get())
                    prop:value=move || title.get()
                    on:focusout=move |ev| {
                        if edit_already_closed() {
                            return;
                        }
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
