use crate::store::ItemStore;
use leptos::prelude::*;
use uuid::Uuid;

#[component]
pub fn DropZone(
    store: ItemStore,
    /// The item before this drop zone (None if this is the first position)
    before_id: Option<Uuid>,
    /// The item after this drop zone (None if this is the last position)
    after_id: Option<Uuid>,
) -> impl IntoView {
    let (is_over, set_is_over) = signal(false);

    let on_dragover = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        if let Some(dt) = ev.data_transfer() {
            dt.set_drop_effect("move");
        }
        set_is_over.set(true);
    };

    let on_dragleave = move |_ev: web_sys::DragEvent| {
        set_is_over.set(false);
    };

    let on_drop = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        ev.stop_propagation();
        set_is_over.set(false);

        if let Some(dt) = ev.data_transfer() {
            if let Ok(dragged_id) = dt.get_data("text/plain") {
                if let Ok(dragged_uuid) = dragged_id.parse::<uuid::Uuid>() {
                    // Insert between before_id and after_id
                    store.reorder_between(dragged_uuid, before_id, after_id);
                }
            }
        }
    };

    view! {
        <div
            class="drop-zone"
            class:drop-zone-hover=move || is_over.get()
            on:dragover=on_dragover
            on:dragleave=on_dragleave
            on:drop=on_drop
        />
    }
}
