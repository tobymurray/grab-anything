use crate::store::ItemStore;
use leptos::prelude::*;
use shared::Permission;
use uuid::Uuid;

/// What a token allows, in words for people.
pub fn access_name(permission: Permission) -> &'static str {
    match permission {
        Permission::Read => "read-only access",
        Permission::Write => "full control",
    }
}

fn what_the_holder_can_do(permission: Permission) -> &'static str {
    match permission {
        Permission::Read => "Whoever has the link can see the list, but not change it.",
        Permission::Write => {
            "Whoever has the link can edit the list, delete it for everyone, create more links, and revoke anyone's access, including yours."
        }
    }
}

#[derive(Clone)]
struct CreatedLink {
    permission: Permission,
    url: String,
    copied: bool,
}

impl CreatedLink {
    fn describe(&self) -> String {
        let kind = match self.permission {
            Permission::Read => "Read-only",
            Permission::Write => "Full-control",
        };
        if self.copied {
            format!("{kind} link copied to the clipboard.")
        } else {
            format!("{kind} link created. Copy it from here:")
        }
    }
}

/// Creates a share link for a list and copies it. Read-only unless full control is chosen.
#[component]
pub fn ShareForm(
    store: ItemStore,
    list_id: Signal<Uuid>,
    #[prop(optional, into)] on_created: Option<Callback<()>>,
) -> impl IntoView {
    let permission = RwSignal::new(Permission::Read);
    let lifetime = RwSignal::new("604800000".to_string());
    let created = RwSignal::new(None::<CreatedLink>);
    let error = RwSignal::new(String::new());
    let working = RwSignal::new(false);
    let help_id = format!("share-help-{}", list_id.get_untracked());

    let create_link = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        if working.get_untracked() {
            return;
        }
        working.set(true);
        created.set(None);
        error.set(String::new());
        let chosen = permission.get_untracked();
        let ttl = lifetime.get_untracked().parse::<i64>().ok().filter(|ms| *ms > 0);
        store.mint_share_token(list_id.get_untracked(), chosen.as_str(), ttl, move |result| {
            leptos::task::spawn_local(async move {
                match result {
                    Ok(token) => {
                        if created.is_disposed() {
                            return; // The form was closed: do not put this link on the clipboard behind the user's back.
                        }
                        let origin = window().location().origin().unwrap_or_default();
                        let url = crate::components::join_view::join_url(&origin, &token);
                        let copied = copy(&url).await;
                        if created.is_disposed() {
                            return;
                        }
                        created.set(Some(CreatedLink {
                            permission: chosen,
                            url,
                            copied,
                        }));
                        if let Some(on_created) = on_created {
                            on_created.run(());
                        }
                    }
                    Err(_) if !store.is_online().get_untracked() => {
                        error.set("You are offline. Creating a link needs a connection.".to_string());
                    }
                    Err(e) => error.set(format!("Could not create link: {e}")),
                }
                working.set(false);
            });
        });
    };

    view! {
        <form class="access-share-form" on:submit=create_link>
            <label class="access-field">
                <span>"Permission"</span>
                <select
                    class="access-permission"
                    aria-describedby=help_id.clone()
                    disabled=move || working.get()
                    prop:value=move || permission.get().as_str()
                    on:change=move |ev| {
                        permission.set(event_target_value(&ev).parse().unwrap_or(Permission::Read));
                        // A link made with other choices must not look like the one chosen now.
                        created.set(None);
                    }
                >
                    <option value="read">"Read only"</option>
                    <option value="write">"Full control"</option>
                </select>
            </label>
            <label class="access-field">
                <span>"Link expires"</span>
                <select
                    class="access-lifetime"
                    prop:value=move || lifetime.get()
                    disabled=move || working.get()
                    on:change=move |ev| {
                        lifetime.set(event_target_value(&ev));
                        created.set(None);
                    }
                >
                    <option value="3600000">"In 1 hour"</option>
                    <option value="86400000">"In 1 day"</option>
                    <option value="604800000">"In 7 days"</option>
                    <option value="2592000000">"In 30 days"</option>
                    <option value="0">"Never"</option>
                </select>
            </label>
            <p
                id=help_id
                class="access-share-help"
                class:full-control=move || permission.get().can_write()
                aria-live="polite"
            >
                {move || what_the_holder_can_do(permission.get())}
            </p>
            <button type="submit" class="access-create">
                {move || if working.get() { "Creating…" } else { "Create share link" }}
            </button>
        </form>
        <p class="access-panel-status" role="status">
            {move || created.get().map_or_else(|| error.get(), |link| link.describe())}
        </p>
        <Show when=move || created.with(Option::is_some)>
            <input
                class="access-link-text"
                type="text"
                readonly
                aria-label="Share link"
                prop:value=move || created.get().map(|link| link.url).unwrap_or_default()
                on:click=move |ev| {
                    let field: web_sys::HtmlInputElement = event_target(&ev);
                    field.select();
                }
            />
        </Show>
    }
}

/// Whether the text is now on the clipboard. The browser may refuse, and offers none without HTTPS.
async fn copy(text: &str) -> bool {
    let window = window();
    window.is_secure_context()
        && wasm_bindgen_futures::JsFuture::from(window.navigator().clipboard().write_text(text))
            .await
            .is_ok()
}
