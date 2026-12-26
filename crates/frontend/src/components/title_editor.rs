use crate::{ENTER_KEY, ESCAPE_KEY};
use leptos::prelude::*;

/// How a [`TitleEditor`] was closed.
pub struct EditOutcome {
    /// The trimmed text, or `None` if the edit was cancelled or changed nothing.
    pub value: Option<String>,
    /// Closed with Enter or Escape, so focus should go back to the button that opened it.
    pub by_keyboard: bool,
}

/// A text box that takes focus when it appears. Enter or leaving it saves, Escape cancels.
/// The parent must remove it when `on_close` runs, which happens exactly once.
#[component]
pub fn TitleEditor(
    initial: String,
    #[prop(into)] class: String,
    on_close: UnsyncCallback<EditOutcome>,
) -> impl IntoView {
    let input_ref = NodeRef::<leptos::html::Input>::new();
    // Removing a focused input fires focusout too, after the edit is already over.
    let closed = StoredValue::new(false);
    let opened_with = StoredValue::new(initial.clone());
    let close = move |save: bool, by_keyboard: bool| {
        // Chromium fires that focusout once the component, and this value, are disposed.
        if closed.try_get_value().unwrap_or(true) {
            return;
        }
        let Some(input) = input_ref.get_untracked() else {
            return;
        };
        closed.set_value(true);
        let text = input.value().trim().to_string();
        // Compared with the text it opened with, not the live one, which a peer may have changed.
        let changed = opened_with.with_value(|opened| opened.trim() != text);
        on_close.run(EditOutcome {
            value: (save && changed).then_some(text),
            by_keyboard,
        });
    };

    let label = format!("Edit {initial}");
    Effect::new(move || {
        if let Some(input) = input_ref.get() {
            // Set here rather than in the view: setting it after select() drops the selection.
            input.set_value(&initial);
            let _ = input.focus();
            input.select();
        }
    });

    view! {
        <input
            type="text"
            class=class
            aria-label=label
            node_ref=input_ref
            on:focusout=move |_| close(true, false)
            // keydown, not keyup: the Enter that opened the editor is released inside it.
            on:keydown=move |ev| {
                if ev.is_composing() {
                    return;
                }
                let key = ev.key_code();
                if key == ENTER_KEY || key == ESCAPE_KEY {
                    ev.prevent_default();
                    close(key == ENTER_KEY, true);
                }
            }
        />
    }
}

/// Focus the element matching `selector` once the current update has rendered.
pub fn focus_after_render(selector: String) {
    use wasm_bindgen::JsCast;
    leptos::task::spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(0).await;
        if let Ok(Some(el)) = document().query_selector(&selector)
            && let Some(html) = el.dyn_ref::<web_sys::HtmlElement>()
        {
            let _ = html.focus();
        }
    });
}
