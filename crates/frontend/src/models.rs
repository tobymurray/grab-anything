use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use shared::Item;
use uuid::Uuid;

use crate::STORAGE_KEY;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Items(pub Vec<Item>);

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

impl Items {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn add(&mut self, todo: Item) {
        self.0.push(todo);
    }

    pub fn remove(&mut self, id: Uuid) {
        self.0.retain(|todo| todo.id != id);
    }

    pub fn remaining(&self) -> usize {
        self.0.iter().filter(|todo| !todo.completed).count()
    }

    pub fn completed(&self) -> usize {
        self.0.iter().filter(|todo| todo.completed).count()
    }

    pub fn clear_completed(&mut self) {
        self.0.retain(|todo| !todo.completed);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Active,
    Completed,
    #[default]
    All,
}
