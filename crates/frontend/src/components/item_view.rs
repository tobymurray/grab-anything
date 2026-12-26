use crate::{
    models::MoveDirection,
    store::{ItemStore, on_page_hidden},
};
use leptos::prelude::*;
use shared::Item;
use std::collections::HashSet;
use uuid::Uuid;

/// Text the user has typed but that is not saved yet. While one exists the field shows it,
/// so an update arriving from another device cannot replace what is being typed.
#[derive(Clone, PartialEq)]
struct Draft {
    text: String,
    /// The saved text when typing started; typing it back again is not an edit.
    base: String,
}

/// Focus an item's summary button without scrolling, if it is on screen.
pub fn focus_summary(id: Uuid) {
    use wasm_bindgen::JsCast;
    let button = document()
        .get_element_by_id(&format!("summary-{id}"))
        .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok());
    if let Some(button) = button {
        let options = web_sys::FocusOptions::new();
        options.set_prevent_scroll(true);
        let _ = button.focus_with_options(&options);
    }
}

/// One to-do: a row with its checkbox and summary, which expands in place to edit the
/// summary and notes. `open` holds the expanded items; being expanded is never synced.
#[component]
pub fn ItemView(
    item: Item,
    store: ItemStore,
    open: RwSignal<HashSet<Uuid>>,
    reordering: RwSignal<bool>,
    visible_ids: Memo<Vec<Uuid>>,
    on_move: UnsyncCallback<(Uuid, MoveDirection)>,
    announce: WriteSignal<String>,
) -> impl IntoView {
    let id = item.id;
    let list_id = item.list_id;
    let read_only = Memo::new(move |_| store.is_read_only(list_id));
    let saved = Memo::new(move |previous: Option<&Item>| {
        store
            .items()
            .with(|items| items.iter().find(|i| i.id == id).cloned())
            .or_else(|| previous.cloned())
            .unwrap_or_else(|| item.clone())
    });
    let title = Memo::new(move |_| saved.with(|i| i.title.clone()));
    let notes = Memo::new(move |_| saved.with(|i| i.notes.clone()));
    let completed = Memo::new(move |_| saved.with(|i| i.completed));
    let has_notes = Memo::new(move |_| notes.with(|n| !n.trim().is_empty()));
    let expanded = Memo::new(move |_| open.with(|open| open.contains(&id)));

    let title_draft = RwSignal::new(None::<Draft>);
    let notes_draft = RwSignal::new(None::<Draft>);
    let type_into = |draft: RwSignal<Option<Draft>>, saved: Memo<String>, text: String| {
        draft.update(|draft| match draft {
            Some(draft) => draft.text = text,
            None => {
                *draft = Some(Draft {
                    text,
                    base: saved.get_untracked(),
                })
            }
        });
    };
    let shown = |draft: RwSignal<Option<Draft>>, saved: Memo<String>| {
        move || {
            draft
                .with(|d| d.as_ref().map(|d| d.text.clone()))
                .unwrap_or_else(|| saved.get())
        }
    };

    let save_notes = move || {
        if let Some(draft) = notes_draft.get_untracked() {
            if draft.text != draft.base {
                store.update_notes(id, draft.text);
            }
            notes_draft.set(None);
        }
    };
    let title_draft_is_blank =
        move || title_draft.with_untracked(|d| d.as_ref().is_some_and(|d| d.text.trim().is_empty()));
    let save_title = move || {
        if title_draft_is_blank() {
            announce.set(format!("The summary can't be empty. Kept {}.", title.get_untracked()));
        } else if let Some(draft) = title_draft.get_untracked()
            && draft.text.trim() != draft.base
        {
            store.update_title(id, draft.text.trim().to_string());
        }
        title_draft.set(None);
    };
    let save_all = move || {
        save_notes();
        save_title();
    };

    // Anything that takes the editor away saves it: collapsing, reorder mode, a filter
    // change, leaving the list, or the page being hidden or closed.
    Effect::watch(
        move || expanded.get(),
        move |expanded, _, _| {
            if !expanded {
                save_all();
            }
        },
        false,
    );
    on_cleanup(save_all);
    on_page_hidden(move || {
        save_notes();
        if !title_draft_is_blank() {
            save_title();
        }
    });

    let collapse = move || {
        save_all();
        focus_summary(id);
        open.update(|open| {
            open.remove(&id);
        });
    };
    let toggle_expanded = move |_| {
        if expanded.get_untracked() {
            collapse();
        } else {
            open.update(|open| {
                open.insert(id);
            });
        }
    };
    let delete = move |_| {
        save_all();
        let neighbour = visible_ids.with_untracked(|ids| {
            let idx = ids.iter().position(|i| *i == id)?;
            ids.get(idx + 1).or_else(|| ids.get(idx.checked_sub(1)?)).copied()
        });
        open.update(|open| {
            open.remove(&id);
        });
        store.delete_item_with_undo(id, neighbour);
    };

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
    let title_field = format!("title-{id}");
    let notes_field = format!("notes-{id}");
    let details_id = format!("details-{id}");

    view! {
        <li
            class="item"
            class:expanded=move || expanded.get()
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
                    prop:disabled=move || reordering.get() || read_only.get()
                    on:change=move |ev| store.set_complete(id, event_target_checked(&ev))
                />
                <button
                    type="button"
                    class="summary"
                    id=format!("summary-{id}")
                    aria-expanded=move || expanded.get().to_string()
                    aria-controls=details_id.clone()
                    prop:disabled=move || reordering.get()
                    on:click=toggle_expanded
                >
                    <span class="summary-text">{move || title.get()}</span>
                    <Show when=move || has_notes.get()>
                        <svg class="notes-marker" viewBox="0 0 16 16" aria-hidden="true">
                            <path d="M2 4h12M2 8h12M2 12h7" />
                        </svg>
                        <span class="visually-hidden">", has notes"</span>
                    </Show>
                </button>
                <Show when=move || reordering.get()>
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
            <Show when=move || expanded.get()>
                <div
                    class="details"
                    id=details_id.clone()
                    on:keydown=move |ev| {
                        if ev.key() == "Escape" && !ev.is_composing() {
                            title_draft.set(None);
                            collapse();
                        }
                    }
                >
                    <label for=title_field.clone()>"Summary"</label>
                    <input
                        type="text"
                        class="edit-title"
                        id=title_field.clone()
                        maxlength=shared::MAX_TEXT_LEN.to_string()
                        autocomplete="off"
                        enterkeyhint="done"
                        prop:readOnly=move || read_only.get()
                        prop:value=shown(title_draft, title)
                        on:input=move |ev| type_into(title_draft, title, event_target_value(&ev))
                        on:blur=move |_| save_title()
                        on:keydown=move |ev| {
                            if ev.key() == "Enter" && !ev.is_composing() {
                                ev.prevent_default();
                                collapse();
                            }
                        }
                    />
                    <label for=notes_field.clone()>"Notes"</label>
                    <textarea
                        class="edit-notes"
                        id=notes_field.clone()
                        rows="4"
                        maxlength=shared::MAX_NOTES_LEN.to_string()
                        placeholder=move || if read_only.get() { "" } else { "Add details" }
                        prop:readOnly=move || read_only.get()
                        prop:value=shown(notes_draft, notes)
                        on:input=move |ev| type_into(notes_draft, notes, event_target_value(&ev))
                        on:blur=move |_| save_notes()
                    />
                    <Show when=move || !read_only.get()>
                        <div class="details-actions">
                            <button
                                type="button"
                                class="delete-item"
                                aria-label=move || format!("Delete {}", title.get())
                                on:click=delete
                            >
                                "Delete"
                            </button>
                        </div>
                    </Show>
                </div>
            </Show>
        </li>
    }
}
