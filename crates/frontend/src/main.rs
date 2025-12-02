use leptos::prelude::*;

use crate::grocery_list::GroceryList;

mod grocery_list;
mod storage;

fn main() {
    mount_to_body(|| {
        view! {
            <div>
                <h1>"Grab Anything"</h1>
                <GroceryList/>
            </div>
        }
    });
}
