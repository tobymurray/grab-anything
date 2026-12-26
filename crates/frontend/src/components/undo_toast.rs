use crate::{
    components::item_view::focus_summary,
    store::{ItemStore, UNDO_WINDOW_MS},
};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;

/// How much longer the toast stays for someone who has the Undo button focused by keyboard.
const KEYBOARD_GRACE_MS: u32 = 20_000;
const KEYBOARD_POLL_MS: u32 = 1_000;

/// Offers to undo the latest deletion, then lets it go through. Lives outside the routes so
/// it survives leaving the list.
#[component]
pub fn UndoToast(store: ItemStore) -> impl IntoView {
    let deferred = store.deferred_delete();
    let undo_ref = NodeRef::<leptos::html::Button>::new();
    let focused_by_keyboard = move || {
        undo_ref
            .get_untracked()
            .is_some_and(|button| button.matches(":focus-visible").unwrap_or(false))
    };

    Effect::new(move || {
        let Some(serial) = deferred.with(|d| d.as_ref().map(|d| d.serial)) else {
            return;
        };
        let still_waiting = move || deferred.with_untracked(|d| d.as_ref().is_some_and(|d| d.serial == serial));
        leptos::task::spawn_local(async move {
            TimeoutFuture::new(UNDO_WINDOW_MS).await;
            let mut grace = KEYBOARD_GRACE_MS;
            while grace > 0 && still_waiting() && focused_by_keyboard() {
                TimeoutFuture::new(KEYBOARD_POLL_MS).await;
                grace -= KEYBOARD_POLL_MS;
            }
            if still_waiting() {
                let had_focus = undo_ref
                    .get_untracked()
                    .is_some_and(|button| button.matches(":focus").unwrap_or(false));
                let neighbour = deferred.with_untracked(|d| d.as_ref().and_then(|d| d.neighbour));
                store.commit_deferred_delete();
                if had_focus && let Some(neighbour) = neighbour {
                    focus_summary(neighbour);
                }
            }
        });
    });

    Effect::new(move || {
        if store.deferred_delete_is_moot() {
            store.undo_delete();
        }
    });

    // The Delete button that had focus is gone with its item; Undo is the natural next stop.
    Effect::new(move || {
        if deferred.with(Option::is_some)
            && let Some(button) = undo_ref.get()
        {
            let _ = button.focus();
        }
    });

    let undo = move |_| {
        if let Some(id) = store.undo_delete() {
            leptos::task::spawn_local(async move {
                TimeoutFuture::new(0).await;
                focus_summary(id);
            });
        }
    };

    view! {
        <div class="undo-toast" class:visible=move || deferred.with(Option::is_some)>
            <span class="undo-toast-text" role="status">
                {move || deferred.with(|d| d.as_ref().map(|d| format!("Deleted {}", d.title)))}
            </span>
            <Show when=move || deferred.with(Option::is_some)>
                <button type="button" class="undo-toast-btn" node_ref=undo_ref on:click=undo>
                    "Undo"
                </button>
            </Show>
        </div>
    }
}
