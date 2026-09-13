use crate::{
    ENTER_KEY,
    app_config::FrontendConfig,
    components::item_view::ItemView,
    models::{Mode, MoveDirection},
    store::ItemStore,
};
use leptos::prelude::*;
use leptos_router::hooks::{use_navigate, use_params_map};
use shared::{Item, calculate_reorder_position};
use uuid::Uuid;
use wasm_bindgen::JsCast;

/// The items of `list_id` that are visible under `mode`, sorted by ascending
/// position. This is exactly the slice of `<li>` elements in the DOM, so an
/// index into it is a DOM index. Both SortableJS's `onEnd` handler and the
/// reorder-mode buttons must use this same slice.
fn visible_sorted_items(items: &[Item], list_id: Uuid, mode: Mode) -> Vec<Item> {
    let mut visible: Vec<Item> = items
        .iter()
        .filter(|i| i.list_id == list_id)
        .filter(|i| match mode {
            Mode::All => true,
            Mode::Active => !i.completed,
            Mode::Completed => i.completed,
        })
        .cloned()
        .collect();
    visible.sort_by(|a, b| a.position.partial_cmp(&b.position).unwrap_or(std::cmp::Ordering::Equal));
    visible
}

/// Compute the `(item_id, new_position)` mutation for moving the row at `idx`
/// one step in `direction`, or `None` if it is already at that end.
fn step_position(slice: &[Item], idx: usize, direction: MoveDirection) -> Option<(Uuid, f64)> {
    let new_idx = match direction {
        MoveDirection::Up => idx.checked_sub(1)?,
        MoveDirection::Down => {
            let next = idx + 1;
            if next >= slice.len() {
                return None;
            }
            next
        }
    };
    calculate_reorder_position(slice, idx, new_idx)
}

/// Return keyboard focus to the moved item's move button once Leptos has
/// re-rendered the list. `<For>` re-sorts keyed nodes in place, so the same
/// `<li>` element is reused; this is the explicit fallback for the case where
/// the browser drops focus when a node is moved (or the button that was
/// pressed is now disabled because the item reached an end of the list).
fn refocus_move_button(item_id: Uuid, direction: MoveDirection) {
    leptos::task::spawn_local(async move {
        // Yield one macrotask so the reactive effect that patches the DOM runs first.
        gloo_timers::future::TimeoutFuture::new(0).await;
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

    // Keep the store's notion of "current list" in step with the route, so a
    // deep link or share link behaves like clicking the card on the dashboard.
    Effect::new(move || {
        let id = list_id();
        if id != Uuid::nil() && store.get_current_list_id() != id {
            store.switch_list(id);
        }
    });

    // Accessible reorder mode (separate from the display-mode filter).
    let reordering = RwSignal::new(false);
    // Text for the polite live region: announces moves and mode changes.
    let announcement = RwSignal::new(String::new());

    // Input ref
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

    // Filtered items for the current list
    let filtered_items = move || {
        let all_items = store.items().get();
        let current_list_id = list_id();
        all_items
            .iter()
            .filter(|item| item.list_id == current_list_id)
            .filter(|item| match mode.get() {
                Mode::All => true,
                Mode::Active => !item.completed,
                Mode::Completed => item.completed,
            })
            .cloned()
            .collect::<Vec<Item>>()
    };

    // Whether the current list has any items at all (any completion state).
    let has_items = move || {
        let current_list_id = list_id();
        store
            .items()
            .with(|items| items.iter().any(|i| i.list_id == current_list_id))
    };

    // IDs of the visible rows in DOM order; drives the disabled state of the
    // per-row "Move up" / "Move down" buttons.
    let visible_ids = Memo::new(move |_| {
        let items = store.items().get();
        visible_sorted_items(&items, list_id(), mode.get())
            .into_iter()
            .map(|i| i.id)
            .collect::<Vec<Uuid>>()
    });

    // Get current list name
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

    let items_signal = store.items();

    let toggle_reorder = move |_| {
        let now_reordering = !reordering.get();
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

    // Reorder-mode move: same slice as the drag handler, one step at a time.
    let on_move = UnsyncCallback::new(move |(item_id, direction): (Uuid, MoveDirection)| {
        let items = store.items().get();
        let slice = visible_sorted_items(&items, list_id(), mode.get());
        let Some(idx) = slice.iter().position(|i| i.id == item_id) else {
            return;
        };
        let new_idx = match direction {
            MoveDirection::Up => idx.checked_sub(1),
            MoveDirection::Down => (idx + 1 < slice.len()).then_some(idx + 1),
        };
        let Some(new_idx) = new_idx else {
            return;
        };
        if let Some((target_id, new_position)) = step_position(&slice, idx, direction) {
            store.update_position(target_id, new_position);
            announcement.set(format!(
                "{} moved to position {} of {}",
                slice[idx].title,
                new_idx + 1,
                slice.len()
            ));
            refocus_move_button(item_id, direction);
        }
    });

    // Initialize SortableJS when the list is mounted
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

            // SortableJS is vendored and precached, but guard anyway: if the
            // script failed to load, reorder mode still works without it.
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

            // Handle selector - only drag from the drag handle
            set("handle", ".drag-handle".into());

            // Animation
            set("animation", 150.into());

            // Ghost class for dragging
            set("ghostClass", "sortable-ghost".into());

            // Drag class
            set("dragClass", "sortable-drag".into());

            // Touch tuning. `forceFallback` is deliberately NOT set: it would
            // replace native desktop drag-and-drop. Instead a short hold is
            // required on touch only, so a finger that starts scrolling is
            // not mistaken for a drag, and the list auto-scrolls while
            // dragging near its edges.
            set("delay", 150.into());
            set("delayOnTouchOnly", true.into());
            set("touchStartThreshold", 4.into());
            set("fallbackTolerance", 3.into());
            set("scroll", true.into());
            set("scrollSensitivity", 60.into());
            set("scrollSpeed", 12.into());

            // On end callback
            let store_clone = store;
            // Both list_id and mode are Copy (all their captures are Leptos
            // signals / ItemStore, which are Copy).
            let list_id_for_drag = list_id;
            let mode_for_drag = mode;
            let on_end = Closure::<dyn Fn(JsValue)>::new(move |evt: JsValue| {
                let old_index = js_sys::Reflect::get(&evt, &"oldIndex".into())
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|f| f as usize);

                let new_index = js_sys::Reflect::get(&evt, &"newIndex".into())
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|f| f as usize);

                if let (Some(old_idx), Some(new_idx)) = (old_index, new_index)
                    && old_idx != new_idx
                {
                    // Build the exact same item slice SortableJS is operating
                    // on: filtered to the current list and current display mode,
                    // sorted by position to match DOM order. Using the full
                    // unfiltered item list would cause old_idx / new_idx to
                    // reference items from other lists.
                    let items = store_clone.items().get();
                    let list_items = visible_sorted_items(&items, list_id_for_drag(), mode_for_drag.get());

                    if let Some((item_id, new_position)) = calculate_reorder_position(&list_items, old_idx, new_idx) {
                        store_clone.update_position(item_id, new_position);
                    }
                }
            });

            set("onEnd", on_end.as_ref().clone());

            // Store the closure so it doesn't get dropped
            on_end.forget();

            // Initialize Sortable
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
                data-ws-state=move || {
                    if store.ws_authenticated_signal().get() { "authenticated" }
                    else if store.ws_connected_signal().get() { "connected" }
                    else { "disconnected" }
                }
            >
                // Offline indicator banner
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

                // Polite live region for reorder announcements (screen readers only).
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
                            <h1>{list_name}</h1>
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
                                                // If we just turned sync ON, trigger an immediate sync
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
                            <Show when=move || has_items() || reordering.get()>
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
                    <form on:submit=on_submit class:hidden=move || reordering.get()>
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
                            each=filtered_items
                            key=|item| item.id
                            children=move |item| view! {
                                <ItemView
                                    item=item
                                    store=store
                                    reordering=reordering
                                    visible_ids=visible_ids
                                    on_move=on_move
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
                                on:click=move |_| set_mode.set(Mode::All)
                            >
                                "All"
                            </a>
                        </li>
                        <li>
                            <a
                                href="#/active"
                                class:selected=move || mode.get() == Mode::Active
                                aria-current=move || (mode.get() == Mode::Active).then_some("true")
                                on:click=move |_| set_mode.set(Mode::Active)
                            >
                                "Active"
                            </a>
                        </li>
                        <li>
                            <a
                                href="#/completed"
                                class:selected=move || mode.get() == Mode::Completed
                                aria-current=move || (mode.get() == Mode::Completed).then_some("true")
                                on:click=move |_| set_mode.set(Mode::Completed)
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
