use frontend::db_service::DbService;
pub use frontend::*;
use leptos::view;

fn main() {
    console_error_panic_hook::set_once();

    leptos::mount::mount_to_body(|| {
        view! {
            <ItemListView db=DbService::new() />
        }
    })
}
