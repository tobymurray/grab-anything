use crate::{store::ItemStore, sync_service::TokenSummary};
use leptos::prelude::*;
use uuid::Uuid;

/// Lists every capability token of a list and lets a write-token holder revoke any of them.
#[component]
pub fn AccessPanel(store: ItemStore, list_id: Signal<Uuid>, announce: WriteSignal<String>) -> impl IntoView {
    let tokens = RwSignal::new(Vec::<TokenSummary>::new());
    let status = RwSignal::new(String::new());
    let loading = RwSignal::new(true);

    let refresh = move || {
        loading.set(true);
        store.list_tokens(list_id.get_untracked(), move |result| {
            loading.set(false);
            match result {
                Ok(list) => {
                    tokens.set(list);
                    status.set(String::new());
                }
                Err(e) => status.set(format!("Could not load access list: {e}")),
            }
        });
    };
    refresh();

    let describe = |t: &TokenSummary| -> String {
        let who = if t.is_current {
            "this device".to_string()
        } else {
            t.created_by_device_id
                .as_deref()
                .map(|d| format!("device {}", d.chars().take(8).collect::<String>()))
                .unwrap_or_else(|| "shared link".to_string())
        };
        format!("{} access for {}", t.permission, who)
    };

    view! {
        <section class="access-panel" aria-label="Who has access">
            <h2 class="access-panel-title">"Who has access"</h2>
            <p class="access-panel-help">
                "Anyone holding one of these tokens can open this list. Revoking one stops that device or link immediately; the holder keeps a read-only copy."
            </p>
            <p class="access-panel-status" role="status">{move || status.get()}</p>
            <Show when=move || loading.get()>
                <p class="access-panel-loading">"Loading…"</p>
            </Show>
            <ul class="access-list">
                <For
                    each=move || tokens.get()
                    key=|t| (t.id, t.revoked_at)
                    children=move |t| {
                        let label = describe(&t);
                        let revoked = t.revoked_at.is_some();
                        let id = t.id;
                        let is_current = t.is_current;
                        let revoke_label = format!("Revoke {label}");
                        let created = format!("created {}", short_date(t.created_at));
                        view! {
                            <li class="access-row" class:revoked=revoked>
                                <span class="access-row-label">
                                    {label.clone()}
                                    <span class="access-row-meta">{created}</span>
                                </span>
                                {if revoked {
                                    view! { <span class="access-badge">"Revoked"</span> }.into_any()
                                } else {
                                    view! {
                                        <button
                                            type="button"
                                            class="access-revoke"
                                            aria-label=revoke_label.clone()
                                            on:click=move |_| {
                                                let label = label.clone();
                                                store.revoke_token_by_id(list_id.get_untracked(), id, is_current, move |result| {
                                                    match result {
                                                        Ok(()) => {
                                                            announce.set(format!("Revoked {label}"));
                                                            refresh();
                                                        }
                                                        Err(e) => status.set(format!("Could not revoke: {e}")),
                                                    }
                                                });
                                            }
                                        >
                                            "Revoke"
                                        </button>
                                    }.into_any()
                                }}
                            </li>
                        }
                    }
                />
            </ul>
        </section>
    }
}

fn short_date(ms: i64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
    date.to_locale_date_string("default", &wasm_bindgen::JsValue::UNDEFINED)
        .into()
}
