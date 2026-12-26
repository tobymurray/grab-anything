use shared::{Item, List, Mutation};
use uuid::Uuid;

/// What the caller has to do after an event, all of it.
#[derive(Debug, Default, PartialEq)]
#[must_use]
pub struct Effects {
    pub lists_changed: bool,
    pub items_changed: bool,
    pub save: Save,
    pub queue: QueueChange,
    pub cursors_changed: bool,
    /// Send this over the WebSocket if it covers the list; it is queued either way.
    pub send: Option<Mutation>,
    /// Changes were missed: start a round over every list.
    pub catch_up: bool,
    /// Changes the server will never accept, no longer queued.
    pub failed: Vec<Mutation>,
    /// This device no longer has the list: drop its tokens.
    pub forgotten: Option<Uuid>,
}

/// Rows to write to storage and ids to delete from it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Save {
    pub lists: Vec<List>,
    pub items: Vec<Item>,
    /// Lists or items.
    pub gone: Vec<Uuid>,
}

impl Save {
    pub fn is_empty(&self) -> bool {
        self.lists.is_empty() && self.items.is_empty() && self.gone.is_empty()
    }
}

/// A change to the stored queue. Every open tab shares that queue, so a tab may only take out
/// what it put in or loaded.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueueChange {
    pub removed: Vec<Mutation>,
    pub added: Vec<Mutation>,
}

impl QueueChange {
    pub(crate) fn between(before: &[Mutation], after: &[Mutation]) -> Self {
        let missing = |from: &[Mutation], other: &[Mutation]| -> Vec<Mutation> {
            from.iter().filter(|m| !other.contains(m)).cloned().collect()
        };
        Self {
            removed: missing(before, after),
            added: missing(after, before),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.added.is_empty()
    }

    pub fn apply_to(&self, mut stored: Vec<Mutation>) -> Vec<Mutation> {
        stored.retain(|m| !self.removed.contains(m) && !self.added.contains(m));
        stored.extend_from_slice(&self.added);
        stored
    }
}
