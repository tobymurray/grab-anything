use crate::Cursors;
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
    /// Send this over the WebSocket if it covers the list; it is queued either way.
    pub send: Option<Mutation>,
    /// Changes were missed: start a round over every list.
    pub catch_up: bool,
    /// Not everything queued for the list was sent: make its next request now.
    pub again: bool,
    /// Changes the server will never accept, no longer queued.
    pub failed: Vec<Mutation>,
    /// This device no longer has the list: drop its tokens.
    pub forgotten: Option<Uuid>,
}

/// Rows to write to storage and ids to delete from it, and then the cursors to store.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Save {
    pub lists: Vec<List>,
    pub items: Vec<Item>,
    /// Lists or items.
    pub gone: Vec<Uuid>,
    /// `items` holds every item of this list: delete the others, which another tab may have saved
    /// without this one knowing.
    pub whole_list: Option<Uuid>,
    /// One for each list with rows here, to store only once the rows are safe.
    pub cursors: Vec<CursorChange>,
}

impl Save {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A change to the stored queue, which every open tab shares: a tab may only take out what it put
/// in or loaded.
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
        stored.retain(|m| !self.removed.contains(m));
        self.add_to(stored)
    }

    pub fn add_to(&self, mut stored: Vec<Mutation>) -> Vec<Mutation> {
        for m in &self.added {
            if !stored.contains(m) {
                stored.push(m.clone());
            }
        }
        stored
    }
}

/// What a tab knew of a list before and after the rows it saves; `None` calls for a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorChange {
    pub list_id: Uuid,
    pub before: Option<i64>,
    pub after: Option<i64>,
}

impl CursorChange {
    /// Once another tab has moved the cursor either may have put back older rows, and a cursor that is
    /// too low only costs a replay, while one that is too high hides changes for good.
    pub fn apply_to(&self, stored: &mut Cursors) {
        let current = stored.get(&self.list_id).copied();
        let cursor = if current == self.before {
            self.after
        } else {
            current.min(self.after)
        };
        match cursor {
            Some(cursor) => stored.insert(self.list_id, cursor),
            None => stored.remove(&self.list_id),
        };
    }
}
