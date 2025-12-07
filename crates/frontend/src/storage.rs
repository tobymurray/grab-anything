use crate::models::Items;
use leptos::prelude::*;
use shared::Item;

use serde::{Serialize, de::DeserializeOwned};

const STORAGE_KEY: &str = "todos-leptos";

pub struct Storage;

impl Storage {
    pub fn load<T>() -> T
    where
        T: Serialize + DeserializeOwned + Default,
    {
        window()
            .local_storage()
            .ok()
            .flatten()
            .and_then(|storage| storage.get_item(STORAGE_KEY).ok().flatten())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save<T>(value: &T)
    where
        T: Serialize,
    {
        if let Ok(Some(storage)) = window().local_storage() {
            if let Ok(json) = serde_json::to_string(value) {
                if storage.set_item(STORAGE_KEY, &json).is_err() {
                    leptos::logging::error!("failed to save to localStorage");
                }
            }
        }
    }
}

impl Default for Items {
    fn default() -> Self {
        let starting_items = window()
            .local_storage()
            .ok()
            .flatten()
            .and_then(|storage| {
                storage
                    .get_item(STORAGE_KEY)
                    .ok()
                    .flatten()
                    .and_then(|value| serde_json::from_str::<Vec<Item>>(&value).ok())
            })
            .unwrap_or_default();
        Self(starting_items)
    }
}
