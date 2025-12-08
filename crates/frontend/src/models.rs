use serde::{Deserialize, Serialize};
use shared::Item;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Items(pub Vec<Item>);

impl Items {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn add(&mut self, item: Item) {
        self.0.push(item);
    }

    pub fn remove(&mut self, id: Uuid) {
        self.0.retain(|item| item.id != id);
    }

    pub fn remaining(&self) -> usize {
        self.0.iter().filter(|item| !item.completed).count()
    }

    pub fn completed(&self) -> usize {
        self.0.iter().filter(|item| item.completed).count()
    }

    pub fn clear_completed(&mut self) {
        self.0.retain(|item| !item.completed);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Active,
    Completed,
    #[default]
    All,
}
