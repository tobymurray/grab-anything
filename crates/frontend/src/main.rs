use leptos::prelude::*;
use leptos::reactive::spawn_local;
use leptos::web_sys;
use wasm_bindgen_futures::JsFuture;

use crate::grocery_list::GroceryList;

mod grocery_list;
mod storage;

fn main() {
    console_error_panic_hook::set_once();

    mount_to_body(|| {
        view! {
            <div>
                <h1>"Grab Anything"</h1>
                <GroceryList/>
            </div>
        }
    });

    register_service_worker();
}

fn register_service_worker() {
    let window = window();
    let navigator = window.navigator();
    let sw_container = navigator.service_worker();

    spawn_local(async move {
        let promise = sw_container.register("/public/service-worker.js");

        // Convert JS Promise into a Rust Future
        match JsFuture::from(promise).await {
            Ok(registration) => {
                web_sys::console::log_1(&format!("SW registered: {:?}", registration).into());
            }
            Err(err) => {
                web_sys::console::error_1(&format!("SW registration failed: {:?}", err).into());
            }
        }
    });
}
