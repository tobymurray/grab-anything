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

    let permission = RwSignal::new("read".to_string());
    let lifetime = RwSignal::new("604800000".to_string());
    let created_link = RwSignal::new(String::new());
    let create_link = move |_: ()| {
        let perm: &'static str = if permission.get_untracked() == "write" {
            "write"
        } else {
            "read"
        };
        let ttl = lifetime.get_untracked().parse::<i64>().ok().filter(|ms| *ms > 0);
        status.set(String::new());
        store.mint_share_token(list_id.get_untracked(), perm, ttl, move |result| match result {
            Ok(token) => {
                let origin = web_sys::window()
                    .and_then(|w| w.location().origin().ok())
                    .unwrap_or_default();
                let url = crate::components::join_view::join_url(&origin, &token);
                if let Some(window) = web_sys::window() {
                    let _ = window.navigator().clipboard().write_text(&url);
                }
                created_link.set(url);
                announce.set(format!("Created a {perm} link; copied to the clipboard."));
                refresh();
            }
            Err(e) => status.set(format!("Could not create link: {e}")),
        });
    };

    let own_device = crate::device_id::get_or_create_device_id();
    let describe = move |t: &TokenSummary| -> String {
        let who = if t.is_current {
            "this device".to_string()
        } else {
            match t.created_by_device_id.as_deref() {
                Some(d) if d == own_device => "shared link (created here)".to_string(),
                Some(d) => format!("device {}", d.chars().take(8).collect::<String>()),
                None => "shared link".to_string(),
            }
        };
        format!("{} access for {}", t.permission, who)
    };

    view! {
        <section class="access-panel" aria-label="Who has access">
            <h2 class="access-panel-title">"Who has access"</h2>
            <p class="access-panel-help">
                "Anyone holding one of these tokens can open this list. Revoking one stops that device or link immediately; the holder keeps a read-only copy, or uses another link they accepted for this list."
            </p>
            <form class="access-share-form" on:submit=move |ev: web_sys::SubmitEvent| { ev.prevent_default(); create_link(()); }>
                <label class="access-field">
                    <span>"Permission"</span>
                    <select
                        class="access-permission"
                        prop:value=move || permission.get()
                        on:change=move |ev| permission.set(event_target_value(&ev))
                    >
                        <option value="read">"Read only"</option>
                        <option value="write">"Read and write"</option>
                    </select>
                </label>
                <label class="access-field">
                    <span>"Link expires"</span>
                    <select
                        class="access-lifetime"
                        prop:value=move || lifetime.get()
                        on:change=move |ev| lifetime.set(event_target_value(&ev))
                    >
                        <option value="3600000">"In 1 hour"</option>
                        <option value="86400000">"In 1 day"</option>
                        <option value="604800000">"In 7 days"</option>
                        <option value="2592000000">"In 30 days"</option>
                        <option value="0">"Never"</option>
                    </select>
                </label>
                <button type="submit" class="access-create">"Create share link"</button>
            </form>
            <Show when=move || !created_link.get().is_empty()>
                <p class="access-created-link">
                    "Share link (copied): "
                    <code class="access-link-text">{move || created_link.get()}</code>
                </p>
            </Show>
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
                        let expired = t
                            .expires_at
                            .is_some_and(|at| at <= shared::current_timestamp_ms());
                        let revoked = t.revoked_at.is_some() || expired;
                        let id = t.id;
                        let is_current = t.is_current;
                        let revoke_label = format!("Revoke {label}");
                        let created = match t.expires_at {
                            Some(_) if expired => format!("created {}, expired", short_date(t.created_at)),
                            Some(at) => format!("created {}, expires {}", short_date(t.created_at), short_date(at)),
                            None => format!("created {}, never expires", short_date(t.created_at)),
                        };
                        let badge = if t.revoked_at.is_some() { "Revoked" } else { "Expired" };
                        view! {
                            <li class="access-row" class:revoked=revoked>
                                <span class="access-row-label">
                                    {label.clone()}
                                    <span class="access-row-meta">{created}</span>
                                </span>
                                {if revoked {
                                    view! { <span class="access-badge">{badge}</span> }.into_any()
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
