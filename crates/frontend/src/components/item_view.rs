use crate::{ENTER_KEY, ESCAPE_KEY, components::item_list_view::Todo, models::Items};
use leptos::{html::Input, prelude::*};
use shared::Item;

#[component]
pub fn ItemView(todo: Item, set_items: WriteSignal<Items>) -> impl IntoView {
    let (editing, set_editing) = signal(false);
    let todo_signal = Todo::from_data(todo.clone());

    // Sync changes back to Items
    Effect::new(move |_| {
        let id = todo_signal.id;
        let title_signal = todo_signal.title.clone();
        let completed_signal = todo_signal.completed.clone();
        set_items.update(|items| {
            if let Some(td) = items.0.iter_mut().find(|td| td.id == id) {
                td.title = title_signal.get();
                td.completed = completed_signal.get();
            }
        });
    });

    let todo_input = NodeRef::<Input>::new();

    let save = move |value: &str| {
        let value = value.trim();
        if value.is_empty() {
            set_items.update(|t| t.remove(todo_signal.id));
        } else {
            todo_signal.title.set(value.to_string());
        }
        set_editing.set(false);
    };

    view! {
        <li class="todo" class:editing=editing class:completed=move || todo_signal.completed.get()>
            <div class="view">
                <input
                    node_ref=todo_input
                    class="toggle"
                    type="checkbox"
                    bind:checked=todo_signal.completed
                />
                <label on:dblclick=move |_| {
                    set_editing.set(true);
                    if let Some(input) = todo_input.get() {
                        _ = input.focus();
                    }
                }>
                    {move || todo_signal.title.get()}
                </label>
                <button
                    class="destroy"
                    on:click=move |_| set_items.update(|t| t.remove(todo_signal.id))
                ></button>
            </div>

            {move || {
                if editing.get() {
                    Some(view! {
                        <input
                            class="edit"
                            class:hidden=move || !editing.get()
                            prop:value=move || todo_signal.title.get()
                            on:focusout:target=move |ev| save(&ev.target().value())
                            on:keyup:target=move |ev| {
                                let key_code = ev.key_code();
                                if key_code == ENTER_KEY {
                                    save(&ev.target().value());
                                } else if key_code == ESCAPE_KEY {
                                    set_editing.set(false);
                                }
                            }
                        />
                    })
                } else {
                    None
                }
            }}
        </li>
    }
}
