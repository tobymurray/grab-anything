use crate::{
    ENTER_KEY,
    app_config::FrontendConfig,
    components::{
        access_panel::AccessPanel,
        item_view::ItemView,
        title_editor::{EditOutcome, TitleEditor, focus_after_render},
    },
    models::{Mode, MoveDirection},
    store::ItemStore,
};
use leptos::prelude::*;
use leptos_router::hooks::{use_navigate, use_params_map};
use shared::Item;
use std::collections::HashSet;
use uuid::Uuid;
use wasm_bindgen::JsCast;

/// The list's items that match the filter, in order. Expanded items (`open`) stay visible
/// whatever the filter says, so ticking one, here or on another device, never takes the
/// editor away from under the user.
fn visible_sorted_items(items: &[Item], list_id: Uuid, mode: Mode, open: &HashSet<Uuid>) -> Vec<Item> {
    let mut visible: Vec<Item> = items
        .iter()
        .filter(|i| i.list_id == list_id)
        .filter(|i| {
            open.contains(&i.id)
                || match mode {
                    Mode::All => true,
                    Mode::Active => !i.completed,
                    Mode::Completed => i.completed,
                }
        })
        .cloned()
        .collect();
    visible.sort_by(|a, b| a.position.cmp(&b.position));
    visible
}

/// `wanted` with the rows already in `current` left in their old order, because a row that
/// Leptos's keyed `<For>` moves loses the focus.
fn keep_rows_in_place(current: &[Item], wanted: &[Item]) -> Vec<Item> {
    let mut new = wanted.iter().filter(|w| !current.iter().any(|c| c.id == w.id));
    let mut rows: Vec<Item> = current
        .iter()
        .filter_map(|c| wanted.iter().find(|w| w.id == c.id).or_else(|| new.next()))
        .cloned()
        .collect();
    rows.extend(new.cloned());
    rows
}

/// The part of `list` matching `selector` that holds the focus, found without `:focus` because
/// Chromium matches that only while the page itself has the focus.
fn focused_within(list: &web_sys::Element, selector: &str) -> Option<web_sys::Element> {
    let found = document().active_element()?.closest(selector).ok().flatten()?;
    list.contains(Some(&found)).then_some(found)
}

/// For when SortableJS misses the end of a press, and would go on holding the row.
fn release_held_row() {
    if let Ok(up) = web_sys::PointerEvent::new("pointerup") {
        let _ = document().dispatch_event(&up);
    }
    // SortableJS listens to this one instead in desktop Safari.
    if let Ok(up) = web_sys::MouseEvent::new("mouseup") {
        let _ = document().dispatch_event(&up);
    }
}

/// Put the rows of `list` in the order of `ids` by moving the others around the focused one,
/// since a browser takes the focus from any element that is moved.
fn arrange_rows(list: &web_sys::Element, ids: &[Uuid]) {
    let row = |id: &Uuid| {
        list.query_selector(&format!(":scope > [data-id='{id}']"))
            .ok()
            .flatten()
    };
    let focused = focused_within(list, "[data-id]");

    let mut next = list.first_element_child();
    for row in ids.iter().filter_map(row) {
        if Some(&row) == focused.as_ref() {
            while let Some(early) = next.filter(|n| *n != row) {
                next = early.next_element_sibling();
                let _ = list.insert_before(&early, row.next_sibling().as_ref());
            }
            next = row.next_element_sibling();
        } else if next.as_ref() == Some(&row) {
            next = row.next_element_sibling();
        } else {
            let _ = list.insert_before(&row, next.as_deref());
        }
    }
}

fn edited_field_top(list: &web_sys::Element) -> Option<f64> {
    focused_within(list, ".details")?;
    Some(document().active_element()?.get_bounding_client_rect().top())
}

fn on_screen(top: f64) -> bool {
    let height = window().inner_height().ok().and_then(|h| h.as_f64());
    height.is_some_and(|height| (0.0..height).contains(&top))
}

fn step_index(len: usize, idx: usize, direction: MoveDirection) -> Option<usize> {
    match direction {
        MoveDirection::Up => idx.checked_sub(1),
        MoveDirection::Down => (idx + 1 < len).then_some(idx + 1),
    }
}

async fn yield_to_event_loop() {
    gloo_timers::future::TimeoutFuture::new(0).await;
}

fn refocus_move_button(item_id: Uuid, direction: MoveDirection) {
    leptos::task::spawn_local(async move {
        yield_to_event_loop().await;
        let (primary, fallback) = match direction {
            MoveDirection::Up => (".move-up", ".move-down"),
            MoveDirection::Down => (".move-down", ".move-up"),
        };
        let doc = document();
        for class in [primary, fallback] {
            let selector = format!("[data-id='{item_id}'] {class}");
            if let Ok(Some(el)) = doc.query_selector(&selector)
                && !el.has_attribute("disabled")
                && let Some(html) = el.dyn_ref::<web_sys::HtmlElement>()
            {
                let _ = html.focus();
                // Focusing a button that still has the focus does not scroll to it.
                let nearest = web_sys::ScrollIntoViewOptions::new();
                nearest.set_block(web_sys::ScrollLogicalPosition::Nearest);
                html.scroll_into_view_with_scroll_into_view_options(&nearest);
                return;
            }
        }
    });
}

#[component]
pub fn ItemListView(store: ItemStore) -> impl IntoView {
    // Get list_id from route params
    let params = use_params_map();
    let list_id = move || {
        params.with(|p| {
            p.get("id")
                .and_then(|id| Uuid::parse_str(id.as_str()).ok())
                .unwrap_or_else(|| store.get_current_list_id())
        })
    };

    let (mode, set_mode) = signal(Mode::Active);
    let navigate = use_navigate();

    Effect::new(move || {
        let id = list_id();
        if id != Uuid::nil() && store.get_current_list_id() != id {
            store.switch_list(id);
        }
    });

    let read_only = Memo::new(move |_| store.is_read_only(list_id()));
    let lost_access = Memo::new(move |_| store.has_lost_access(list_id()));
    let reordering = RwSignal::new(false);
    let open = RwSignal::new(HashSet::<Uuid>::new());
    let show_mode = move |mode: Mode| {
        open.set(HashSet::new());
        set_mode.set(mode);
    };
    let access_open = RwSignal::new(false);
    let announcement = RwSignal::new(String::new());

    let input_ref = NodeRef::<leptos::html::Input>::new();

    // Todo list ref for SortableJS
    let todo_list_ref = NodeRef::<leptos::html::Ul>::new();

    // Add item handler
    let on_key = move |ev: web_sys::KeyboardEvent| {
        if ev.key_code() == ENTER_KEY
            && let Some(input) = input_ref.get()
        {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                store.add_item_to_list(list_id(), title);
                input.set_value("");
            }
        }
    };

    let on_submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default(); // Prevent actual form submission
        if let Some(input) = input_ref.get() {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                store.add_item_to_list(list_id(), title);
                input.set_value("");
            }
        }
    };

    // Handle iOS "Done" button (blur event)
    let on_blur = move |_ev: web_sys::FocusEvent| {
        if let Some(input) = input_ref.get() {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                store.add_item_to_list(list_id(), title);
                input.set_value("");
            }
        }
    };

    let has_items = move || {
        let current_list_id = list_id();
        store
            .items()
            .with(|items| items.iter().any(|i| i.list_id == current_list_id))
    };

    let visible_ids = Memo::new(move |_| {
        let items = store.items().get();
        open.with(|open| visible_sorted_items(&items, list_id(), mode.get(), open))
            .into_iter()
            .map(|i| i.id)
            .collect::<Vec<Uuid>>()
    });

    // Not in the list's order, which `arrange_rows` gives the DOM.
    let rows = RwSignal::new(Vec::<Item>::new());
    let latest_change = StoredValue::new(0_u32);
    // Where the edited field was before the changes that are not arranged yet, if on screen:
    // the page must not follow a field the user has scrolled away from.
    let field_top = StoredValue::new(None::<f64>);
    // While a row is held, changes to the list wait, as if they came in after it was let go:
    // SortableJS takes rows that shift under the pointer for a move, and puts back a removed one.
    let holding = RwSignal::new(false);
    let picked_up_from = StoredValue::new(Vec::<Item>::new());
    Effect::new(move || {
        let ids = visible_ids.get();
        if holding.get() {
            return;
        }
        let Some(list) = todo_list_ref.get() else {
            return;
        };
        if field_top.get_value().is_none() {
            field_top.set_value(edited_field_top(&list).filter(|top| on_screen(*top)));
        }
        latest_change.update_value(|n| *n = n.wrapping_add(1));
        let this_change = latest_change.get_value();
        let items = store.items().get_untracked();
        let wanted: Vec<Item> = ids
            .iter()
            .filter_map(|id| items.iter().find(|i| i.id == *id).cloned())
            .collect();
        rows.update(|rows| *rows = keep_rows_in_place(rows, &wanted));
        leptos::task::spawn_local(async move {
            // Until `<For>` has rendered, but before the browser paints.
            leptos::task::tick().await;
            // Overtaken by a later change, or the view is gone.
            if latest_change.try_get_value() != Some(this_change) {
                return;
            }
            arrange_rows(&list, &ids);
            let before = field_top.get_value();
            field_top.set_value(None);
            if let (Some(before), Some(now)) = (before, edited_field_top(&list))
                && before != now
            {
                window().scroll_by_with_x_and_y(0.0, now - before);
            }
        });
    });

    let list_name = move || {
        let current_list_id = list_id();
        store.lists.with(|lists| {
            lists
                .iter()
                .find(|l| l.id == current_list_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "List".to_string())
        })
    };

    let renaming = RwSignal::new(false);
    let close_rename = UnsyncCallback::new(move |outcome: EditOutcome| {
        renaming.set(false);
        if let Some(name) = outcome.value
            && !name.is_empty()
            && name != untrack(list_name)
            && store.rename_list(untrack(list_id), name.clone())
        {
            announcement.set(format!("List renamed to {name}."));
        }
        if outcome.by_keyboard {
            focus_after_render(".rename-list".to_string());
        }
    });

    let items_signal = store.items();

    let toggle_reorder = move |_| {
        let now_reordering = !reordering.get();
        open.set(HashSet::new());
        reordering.set(now_reordering);
        announcement.set(
            if now_reordering {
                "Reorder mode on. Use the Move up and Move down buttons to change the order of items."
            } else {
                "Reorder mode off."
            }
            .to_string(),
        );
    };

    let on_move = UnsyncCallback::new(move |(item_id, direction): (Uuid, MoveDirection)| {
        let items = store.items().get();
        let slice = open.with_untracked(|open| visible_sorted_items(&items, list_id(), mode.get(), open));
        let Some(idx) = slice.iter().position(|i| i.id == item_id) else {
            return;
        };
        let Some(new_idx) = step_index(slice.len(), idx, direction) else {
            return;
        };
        if store.move_row(&slice, idx, new_idx) {
            announcement.set(format!(
                "{} moved to position {} of {}",
                slice[idx].title,
                new_idx + 1,
                slice.len()
            ));
            refocus_move_button(item_id, direction);
        }
    });

    // SortableJS misses a cancelled touch in some browsers.
    let on_cancel = window_event_listener(leptos::ev::pointercancel, |ev| {
        if ev.pointer_type() == "touch" {
            release_held_row();
        }
    });
    on_cleanup(move || on_cancel.remove());
    // The page may not hear the end of a press, such as one in a menu or another tab.
    let on_pointer_move = window_event_listener(leptos::ev::pointermove, move |ev| {
        if holding.get_untracked() && ev.pointer_type() != "touch" && ev.buttons() == 0 {
            release_held_row();
        }
    });
    on_cleanup(move || on_pointer_move.remove());

    Effect::new(move || {
        if let Some(list_element) = todo_list_ref.get() {
            use wasm_bindgen::prelude::*;

            #[wasm_bindgen]
            extern "C" {
                #[wasm_bindgen(js_namespace = window, js_name = Sortable)]
                type Sortable;

                #[wasm_bindgen(constructor, js_namespace = window, catch)]
                fn new(element: &web_sys::Element, options: &JsValue) -> Result<Sortable, JsValue>;
            }

            let has_sortable = js_sys::Reflect::has(&js_sys::global(), &"Sortable".into()).unwrap_or(false);
            if !has_sortable {
                crate::log_debug!(
                    "⚠️ window.Sortable is undefined; drag-and-drop disabled, reorder mode still available"
                );
                return;
            }

            let options = js_sys::Object::new();
            let set = |key: &str, value: JsValue| {
                let _ = js_sys::Reflect::set(&options, &key.into(), &value);
            };

            set("handle", ".drag-handle".into());
            set("animation", 150.into());
            set("ghostClass", "sortable-ghost".into());
            set("dragClass", "sortable-drag".into());
            set("delay", 150.into());
            set("delayOnTouchOnly", true.into());
            set("touchStartThreshold", 4.into());
            set("fallbackTolerance", 3.into());
            set("scroll", true.into());
            set("scrollSensitivity", 60.into());
            set("scrollSpeed", 12.into());

            let on_choose =
                Closure::<dyn Fn()>::new(move || {
                    // The view can go in the `delay` before a touch counts as a hold.
                    if holding.is_disposed() {
                        return;
                    }
                    let items = store.items().get_untracked();
                    picked_up_from.set_value(open.with_untracked(|open| {
                        visible_sorted_items(&items, untrack(list_id), mode.get_untracked(), open)
                    }));
                    holding.set(true);
                });
            set("onChoose", on_choose.as_ref().clone());
            on_choose.forget();

            // Not `onEnd`, which does not follow a press that never became a drag.
            let on_unchoose = Closure::<dyn Fn()>::new(move || {
                holding.try_set(false);
            });
            set("onUnchoose", on_unchoose.as_ref().clone());
            on_unchoose.forget();

            let on_end = Closure::<dyn Fn(JsValue)>::new(move |evt: JsValue| {
                let dragged = js_sys::Reflect::get(&evt, &"item".into())
                    .ok()
                    .and_then(|v| v.dyn_into::<web_sys::Element>().ok())
                    .and_then(|row| Uuid::parse_str(&row.get_attribute("data-id")?).ok());

                let new_index = js_sys::Reflect::get(&evt, &"newIndex".into())
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|f| f as usize);

                // None once the view is gone.
                if let (Some(dragged), Some(new_idx), Some(rows)) = (dragged, new_index, picked_up_from.try_get_value())
                    && let Some(old_idx) = rows.iter().position(|i| i.id == dragged)
                    && visible_ids.try_with_untracked(|ids| ids.contains(&dragged)) == Some(true)
                {
                    store.move_row(&rows, old_idx, new_idx);
                }
            });

            set("onEnd", on_end.as_ref().clone());

            on_end.forget();

            if let Err(_err) = Sortable::new(&list_element, &options) {
                crate::log_debug!("⚠️ Sortable initialisation failed: {:?}", _err);
            }
        }
    });

    view! {
        <main>
            <section
                class="todoapp"
                class:reordering=move || reordering.get()
                class:read-only=move || read_only.get()
                data-ws-state=move || {
                    if store.ws_authenticated_signal().get() { "authenticated" }
                    else if store.ws_connected_signal().get() { "connected" }
                    else { "disconnected" }
                }
            >
                <div
                    class="offline-banner"
                    role="status"
                    class:visible=move || !store.is_online().get()
                >
                    <span class="offline-icon" aria-hidden="true">"📡"</span>
                    <span class="offline-text">
                        "Offline - changes will sync when reconnected"
                    </span>
                </div>

                <div class="access-lost" role="status">
                    {move || lost_access.get().then_some(
                        "This device no longer has access to this list. Your copy stays here, but it no longer syncs and can't be changed. Ask for a new share link."
                    )}
                </div>

                <div class="visually-hidden reorder-live" aria-live="polite" aria-atomic="true">
                    {move || announcement.get()}
                </div>

                <header class="header">
                    <div class="header-bar">
                        <div class="header-bar-left">
                            <button
                                type="button"
                                class="header-button"
                                aria-label="Back to lists"
                                on:click=move |_| {
                                    navigate("/", Default::default());
                                }
                            >
                                "← Back"
                            </button>
                            <Show
                                when=move || renaming.get() && !read_only.get()
                                fallback=move || view! {
                                    <h1>{list_name}</h1>
                                    <Show
                                        when=move || !read_only.get()
                                        fallback=|| view! { <span class="read-only-badge">"Read only"</span> }
                                    >
                                        <button
                                            type="button"
                                            class="header-button rename-list"
                                            aria-label=move || format!("Rename {}", list_name())
                                            on:click=move |_| renaming.set(true)
                                        >
                                            "Rename"
                                        </button>
                                    </Show>
                                }
                            >
                                <TitleEditor initial=untrack(list_name) class="rename-input" on_close=close_rename />
                            </Show>
                        </div>
                        <div class="header-bar-right">
                            {move || {
                                let frontend_config = FrontendConfig::get();
                                if frontend_config.environment == "development" {
                                    view! {
                                        <button
                                            type="button"
                                            class="header-button"
                                            style="font-size: 12px;"
                                            on:click=move |_| {
                                                let was_enabled = store.config().enable_server_sync.get();
                                                store.config().toggle_server_sync();
                                                if !was_enabled {
                                                    store.trigger_sync();
                                                }
                                            }
                                        >
                                            {move || if store.config().enable_server_sync.get() {
                                                "🔄 Sync: ON"
                                            } else {
                                                "⏸️ Sync: OFF"
                                            }}
                                        </button>
                                    }.into_any()
                                } else {
                                    ().into_any()
                                }
                            }}
                            <Show when=move || !read_only.get()>
                                <button
                                    type="button"
                                    class="header-button access-toggle"
                                    aria-expanded=move || access_open.get().to_string()
                                    aria-controls="access-panel"
                                    on:click=move |_| {
                                        let open = !access_open.get();
                                        access_open.set(open);
                                        announcement.set(if open { "Access panel opened." } else { "Access panel closed." }.to_string());
                                    }
                                >
                                    "Access"
                                </button>
                            </Show>
                            <Show when=move || !read_only.get() && (has_items() || reordering.get())>
                                <button
                                    type="button"
                                    class="header-button reorder-toggle"
                                    aria-pressed=move || reordering.get().to_string()
                                    on:click=toggle_reorder
                                >
                                    {move || if reordering.get() { "Done" } else { "Reorder" }}
                                </button>
                            </Show>
                        </div>
                    </div>
                    <div id="access-panel" class:hidden=move || !access_open.get()>
                        <Show when=move || access_open.get() && !read_only.get()>
                            <AccessPanel
                                store=store
                                list_id=Signal::derive(list_id)
                                announce=announcement.write_only()
                            />
                        </Show>
                    </div>
                    <form on:submit=on_submit class:hidden=move || reordering.get() || read_only.get()>
                        <input
                            placeholder="Grab anything?"
                            aria-label="New item"
                            node_ref=input_ref
                            on:keydown=on_key
                            on:blur=on_blur
                            autofocus
                        />
                    </form>
                </header>
                <section class="main" class:hidden=move || items_signal.get().is_empty()>
                    <ul class="todo-list" node_ref=todo_list_ref>
                        <For
                            each=move || rows.get()
                            key=|item| item.id
                            children=move |item| view! {
                                <ItemView
                                    item=item
                                    store=store
                                    open=open
                                    reordering=reordering
                                    visible_ids=visible_ids
                                    on_move=on_move
                                    announce=announcement.write_only()
                                />
                            }
                        />
                    </ul>
                </section>
                <footer class="footer" class:hidden=move || items_signal.get().is_empty()>
                    <span class="item-count">
                        <strong>{move || items_signal.get().iter().filter(|i| !i.completed).count()}</strong>
                        " item(s) left"
                    </span>
                    <ul class="filters" aria-label="Filter items">
                        <li>
                            <a
                                href="#/"
                                class:selected=move || mode.get() == Mode::All
                                aria-current=move || (mode.get() == Mode::All).then_some("true")
                                on:click=move |_| show_mode(Mode::All)
                            >
                                "All"
                            </a>
                        </li>
                        <li>
                            <a
                                href="#/active"
                                class:selected=move || mode.get() == Mode::Active
                                aria-current=move || (mode.get() == Mode::Active).then_some("true")
                                on:click=move |_| show_mode(Mode::Active)
                            >
                                "Active"
                            </a>
                        </li>
                        <li>
                            <a
                                href="#/completed"
                                class:selected=move || mode.get() == Mode::Completed
                                aria-current=move || (mode.get() == Mode::Completed).then_some("true")
                                on:click=move |_| show_mode(Mode::Completed)
                            >
                                "Completed"
                            </a>
                        </li>
                    </ul>
                </footer>
            </section>
        </main>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(names: &str) -> Vec<Item> {
        names
            .chars()
            .map(|c| Item {
                id: Uuid::from_u128(c as u128),
                ..Item::new(Uuid::nil(), c.to_string(), "a0".to_string())
            })
            .collect()
    }

    fn kept(current: &str, wanted: &str) -> String {
        keep_rows_in_place(&items(current), &items(wanted))
            .iter()
            .map(|i| i.title.as_str())
            .collect()
    }

    #[test]
    fn rows_that_stay_are_never_reordered() {
        assert_eq!(kept("", "abc"), "abc");
        assert_eq!(kept("abc", "cab"), "abc", "moves");
        assert_eq!(kept("abc", "xabc"), "abcx", "an add");
        assert_eq!(kept("abc", "ca"), "ac", "a delete");
        assert_eq!(kept("abc", "cxb"), "xbc", "an add takes the place of a delete");
        assert_eq!(kept("abc", "xyzc"), "xycz", "more adds than deletes");
        assert_eq!(kept("abcd", "dx"), "xd", "more deletes than adds");
        assert_eq!(kept("abc", "xyz"), "xyz", "another list");
        assert_eq!(kept("abc", ""), "");
    }
}
