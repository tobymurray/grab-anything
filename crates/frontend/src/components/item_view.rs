use crate::{
    components::title_editor::{EditOutcome, TitleEditor, focus_after_render},
    models::MoveDirection,
    store::ItemStore,
};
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
    let list_id = item.list_id;
    let locked = move || reordering.get() || store.is_read_only(list_id);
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

    let close_editor = UnsyncCallback::new(move |outcome: EditOutcome| {
        set_editing.set(false);
        match outcome.value {
            Some(value) if value.is_empty() => store.delete_item(id),
            Some(value) if value != title.get_untracked() => store.update_title(id, value),
            _ => {}
        }
        if outcome.by_keyboard {
            focus_after_render(format!("[data-id='{id}'] .edit-title"));
        }
    });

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
                    prop:disabled=locked
                    on:change=move |ev| {
                        let input: web_sys::HtmlInputElement = ev.target().unwrap().unchecked_into();
                        store.set_complete(id, input.checked());
                    }
                />
                <label on:dblclick=move |_| {
                    if !locked() {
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
                            class="edit-title"
                            aria-label=move || format!("Edit {}", title.get())
                            on:click=move |_| set_editing.set(true)
                        />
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
                <TitleEditor initial=title.get_untracked() class="edit" on_close=close_editor />
            </Show>
        </li>
    }
}
