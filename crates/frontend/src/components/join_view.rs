use leptos::prelude::*;
use leptos_router::hooks::use_navigate;
use serde::Deserialize;
use uuid::Uuid;

use crate::{app_config::FrontendConfig, store::ItemStore};

#[derive(Debug, Clone, Deserialize)]
struct TokenInfo {
    list_id: Uuid,
    list_name: String,
    permission: String,
}

#[derive(Clone)]
enum JoinState {
    Loading,
    Ready(TokenInfo),
    Error(String),
}

/// A share link. The token travels in the fragment, which browsers never send to the
/// server, so it cannot reach a proxy or access log.
pub fn join_url(origin: &str, token: &str) -> String {
    format!("{origin}/join#{token}")
}

/// Reads the token out of the fragment, then drops the fragment from the address bar
/// and this history entry.
fn take_token_from_fragment() -> String {
    let Some(window) = web_sys::window() else {
        return String::new();
    };
    let token = window
        .location()
        .hash()
        .unwrap_or_default()
        .trim_start_matches('#')
        .to_string();
    if !token.is_empty()
        && let Ok(history) = window.history()
    {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some("/join"));
    }
    token
}

#[component]
pub fn JoinView(store: ItemStore) -> impl IntoView {
    let navigate = use_navigate();
    let state = RwSignal::new(JoinState::Loading);

    let token_val = take_token_from_fragment();
    let config = FrontendConfig::get();
    let token_for_accept = token_val.clone();

    leptos::task::spawn_local(async move {
        let url = format!("{}/api/tokens/info", config.api_url);
        let result: Result<TokenInfo, String> = async {
            if token_val.is_empty() {
                return Err("This link has no invite token in it.".to_string());
            }
            let resp = gloo_net::http::Request::get(&url)
                .header("Authorization", &format!("Bearer {token_val}"))
                .send()
                .await
                .map_err(|e| format!("Network error: {:?}", e))?;
            if !resp.ok() {
                return Err(format!("Invalid or expired token (HTTP {})", resp.status()));
            }
            resp.json::<TokenInfo>()
                .await
                .map_err(|e| format!("Failed to parse response: {:?}", e))
        }
        .await;

        state.set(match result {
            Ok(info) => JoinState::Ready(info),
            Err(msg) => JoinState::Error(msg),
        });
    });

    view! {
        <div class="join-view">
            <div class="join-card">
                {move || {
                    let navigate = navigate.clone();
                    match state.get() {
                        JoinState::Loading => view! {
                            <div class="join-loading" role="status"><p>"Loading..."</p></div>
                        }.into_any(),
                        JoinState::Error(msg) => view! {
                            <div class="join-error" role="alert">
                                <h2>"Invalid Invite Link"</h2>
                                <p>{msg}</p>
                                <button type="button" on:click=move |_| { navigate("/", Default::default()); }>
                                    "Go Home"
                                </button>
                            </div>
                        }.into_any(),
                        JoinState::Ready(info) => {
                            let list_id = info.list_id;
                            let list_name = info.list_name.clone();
                            let permission = info.permission.clone();
                            let permission_display = permission.clone();
                            let tok = token_for_accept.clone();
                            let nav_accept = navigate.clone();
                            view! {
                                <div class="join-prompt">
                                    <h2>"You've been invited"</h2>
                                    <p>
                                        "Join " <strong>{list_name}</strong>
                                        " with " <em>{permission_display}</em> " access?"
                                    </p>
                                    <div class="join-actions">
                                        <button
                                            type="button"
                                            class="join-accept"
                                            on:click=move |_| {
                                                store.import_token(list_id, tok.clone(), permission.clone());
                                                nav_accept(&format!("/list/{}", list_id), Default::default());
                                            }
                                        >
                                            "Accept"
                                        </button>
                                        <button
                                            type="button"
                                            class="join-cancel"
                                            on:click=move |_| { navigate("/", Default::default()); }
                                        >
                                            "Cancel"
                                        </button>
                                    </div>
                                </div>
                            }.into_any()
                        }
                    }
                }}
            </div>
        </div>
    }
}
