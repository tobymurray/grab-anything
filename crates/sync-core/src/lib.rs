//! The client's sync state and rules, without the browser: events go in, and the [`Effects`]
//! to carry out come back. Times and ids are passed in, and nothing here waits or draws.

mod effects;

pub use effects::{Effects, QueueChange, Save};

use shared::{Item, List, Mutation, Snapshot, SyncResponse};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Per-list position in the server's numbering of changes (`list_seq`). A list without one
/// needs a snapshot.
pub type Cursors = BTreeMap<Uuid, i64>;

/// What this device's storage held when the tab started.
#[derive(Debug, Default)]
pub struct Stored {
    pub lists: Vec<List>,
    pub items: Vec<Item>,
    pub queue: Vec<Mutation>,
    pub cursors: Cursors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    PendingOnly,
    AllKnownLists,
}

/// The lists this device holds a token for, by what is known of the best one.
#[derive(Debug, Clone, Default)]
pub struct Access {
    pub usable: BTreeSet<Uuid>,
    /// It may have expired, which only the server can tell: asked in every round.
    pub doubtful: BTreeSet<Uuid>,
    /// The server has refused every token.
    pub lost: BTreeSet<Uuid>,
}

/// What to send to the server for one list.
#[derive(Debug, Clone)]
pub struct Request {
    pub list_id: Uuid,
    pub mutations: Vec<Mutation>,
    pub since: Option<i64>,
}

/// Why a [`Request`] got no response, as far as the sync rules care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No answer, or one that says to try again.
    Retry,
    ListDeleted,
    /// The server does not know the token, and may never: ask again only when everything is synced.
    NotRecognised,
    /// The token only grants read access.
    ReadOnly,
    /// Sending the same again can never work.
    Final,
}

#[derive(Debug, Default)]
pub struct SyncCore {
    lists: Vec<List>,
    items: Vec<Item>,
    /// Local changes the server has not confirmed.
    queue: Vec<Mutation>,
    /// The part of the stored queue that this tab knows about.
    stored_queue: Vec<Mutation>,
    cursors: Cursors,
    /// Items the server has said are deleted, as list and item, since a message it sent before a
    /// deletion can arrive after it and still carry the item. Our own unsent deletions are not
    /// included: the server may refuse them.
    deleted: BTreeSet<(Uuid, Uuid)>,
    /// Highest `updated_at` this tab has stamped, so stamps never go backwards.
    last_stamp: i64,
    restored: bool,
    round_running: bool,
    /// Set when a full round was wanted but could not run, or a list failed with a
    /// retriable error; the next round then syncs every known list.
    full_round_owed: bool,
}

impl SyncCore {
    pub fn lists(&self) -> &[List] {
        &self.lists
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn queue(&self) -> &[Mutation] {
        &self.queue
    }

    pub fn cursors(&self) -> &Cursors {
        &self.cursors
    }

    pub fn is_restored(&self) -> bool {
        self.restored
    }

    /// Take in what storage held. Changes made before it was read are kept.
    pub fn restore(&mut self, stored: Stored) -> Effects {
        self.cursors = stored.cursors;
        // The cursor of a list that is no longer stored would hide the list's items.
        self.cursors.retain(|id, _| stored.lists.iter().any(|l| l.id == *id));
        self.lists = shared::merge_lists_lww(stored.lists, std::mem::take(&mut self.lists));
        self.items = shared::merge_items_lww(stored.items, std::mem::take(&mut self.items));
        self.queue = stored.queue;
        Mutation::sort_by_dependency(&mut self.queue);
        self.stored_queue = self.queue.clone();
        self.restored = true;
        let mut touched = BTreeSet::new();
        for m in self.queue.clone() {
            self.apply(&m, &mut touched);
        }
        Effects {
            lists_changed: true,
            items_changed: true,
            ..self.effects(touched)
        }
    }

    /// The `updated_at` for a new change to the item or list `id`: newer than its current one and
    /// than anything stamped before, even if the clock has gone backwards.
    pub fn stamp(&mut self, id: Uuid, now: i64) -> i64 {
        let item = self.items.iter().find(|i| i.id == id).map(|i| i.updated_at);
        let list = self.lists.iter().find(|l| l.id == id).map(|l| l.updated_at);
        let seen = item.or(list).unwrap_or(0).max(self.last_stamp);
        self.last_stamp = now.max(seen.saturating_add(1));
        self.last_stamp
    }

    /// A change made on this device. An invalid one has no effects.
    pub fn edit(&mut self, mutation: Mutation) -> Effects {
        if mutation.validate().is_err() {
            return Effects::default();
        }
        let mut touched = BTreeSet::new();
        self.apply(&mutation, &mut touched);
        self.queue.retain(|m| !m.equals_for_dedup(&mutation));
        self.queue.push(mutation.clone());
        Effects {
            send: Some(mutation),
            ..self.effects(touched)
        }
    }

    /// Delete a list for everyone. Its unsent changes are dropped: the server would refuse them.
    pub fn delete_list(&mut self, list_id: Uuid) -> Effects {
        self.queue.retain(|m| m.list_id() != list_id);
        self.edit(Mutation::ListDelete(list_id))
    }

    /// Drop this device's copy of a list, with everything known about it.
    pub fn forget_list(&mut self, list_id: Uuid) -> Effects {
        let mut touched = BTreeSet::new();
        self.apply(&Mutation::ListDelete(list_id), &mut touched);
        self.queue.retain(|m| m.list_id() != list_id);
        let cursors_changed = self.cursors.remove(&list_id).is_some();
        Effects {
            forgotten: Some(list_id),
            cursors_changed,
            ..self.effects(touched)
        }
    }

    /// Make the list's next sync start from a snapshot.
    pub fn forget_cursor(&mut self, list_id: Uuid) -> Effects {
        Effects {
            cursors_changed: self.cursors.remove(&list_id).is_some(),
            ..Effects::default()
        }
    }

    /// Queue changes again that the server had refused.
    pub fn requeue(&mut self, mutations: impl IntoIterator<Item = Mutation>) -> Effects {
        self.queue.extend(mutations);
        self.effects(BTreeSet::new())
    }

    /// A change the server announced over the WebSocket, as number `seq` of its list.
    pub fn announced(&mut self, mutation: &Mutation, seq: i64) -> Effects {
        let list_id = mutation.list_id();
        let cursor = self.cursors.get(&list_id).copied();
        let next = cursor.is_some_and(|c| seq == c + 1);
        if next {
            self.cursors.insert(list_id, seq);
        }
        self.queue.retain(|m| !mutation.settles(m));
        let mut touched = BTreeSet::new();
        // A snapshot leaves out items deleted before it, so an add from before it could bring one back.
        if cursor.is_none_or(|c| seq > c) {
            self.apply_from_server(mutation, &mut touched);
        }
        Effects {
            cursors_changed: next,
            catch_up: cursor.is_some_and(|c| seq > c + 1),
            ..self.effects(touched)
        }
    }

    /// The lists to sync now, or `None` if no round can or need run. A round that starts must end
    /// with [`Self::end_round`].
    pub fn begin_round(&mut self, scope: Scope, access: &Access) -> Option<Vec<Uuid>> {
        if !self.restored {
            return None;
        }
        if self.round_running {
            self.full_round_owed |= scope == Scope::AllKnownLists;
            return None;
        }
        let every_list = std::mem::take(&mut self.full_round_owed) || scope == Scope::AllKnownLists;
        let mut targets: Vec<Uuid> = self.queue.iter().map(Mutation::list_id).collect();
        targets.extend(&access.doubtful);
        if every_list {
            targets.extend(&access.usable);
            targets.extend(self.lists.iter().map(|l| l.id));
        }
        let mut seen = BTreeSet::new();
        targets.retain(|id| seen.insert(*id) && !access.lost.contains(id));
        self.round_running = !targets.is_empty();
        self.round_running.then_some(targets)
    }

    /// What to register with the server for a list this device has no token for.
    pub fn list_to_register(&self, list_id: Uuid) -> Option<List> {
        let queued_add = self.queue.iter().find_map(|m| match m {
            Mutation::ListAdd(l) if l.id == list_id => Some(l),
            _ => None,
        });
        self.lists.iter().find(|l| l.id == list_id).or(queued_add).cloned()
    }

    pub fn end_round(&mut self) {
        self.round_running = false;
    }

    /// Have the next round sync every known list.
    pub fn owe_full_round(&mut self) {
        self.full_round_owed = true;
    }

    /// The next request for a list. Changes queued before the list became read-only fail here;
    /// the snapshot asked for then undoes them locally.
    pub fn request(&mut self, list_id: Uuid, read_only: bool) -> (Request, Effects) {
        let mut mutations: Vec<Mutation> = self.queue.iter().filter(|m| m.list_id() == list_id).cloned().collect();
        Mutation::sort_by_dependency(&mut mutations);
        let mut effects = Effects::default();
        if read_only && !mutations.is_empty() {
            let cursors_changed = self.cursors.remove(&list_id).is_some();
            effects = Effects {
                cursors_changed,
                ..self.fail(std::mem::take(&mut mutations))
            };
        }
        let since = self.cursors.get(&list_id).copied();
        let request = Request {
            list_id,
            mutations,
            since,
        };
        (request, effects)
    }

    /// The server's answer to `request`. A read-only list has no local changes worth keeping, so
    /// a snapshot replaces it.
    pub fn answered(&mut self, request: Request, answer: Result<SyncResponse, Refusal>, read_only: bool) -> Effects {
        let Request { list_id, mutations, .. } = request;
        match answer {
            Ok(response) => {
                self.queue.retain(|m| !mutations.contains(m));
                let mut touched = BTreeSet::new();
                if response.reset {
                    // The server may have been restored from a backup that still has them.
                    self.deleted.retain(|(list, _)| *list != list_id);
                }
                if let Some(snapshot) = response.snapshot {
                    self.apply_snapshot(snapshot, read_only, &mut touched);
                }
                for m in &response.mutations {
                    self.apply_from_server(m, &mut touched);
                }
                self.cursors.insert(list_id, response.cursor);
                Effects {
                    cursors_changed: true,
                    ..self.effects(touched)
                }
            }
            Err(Refusal::Retry) => {
                self.full_round_owed = true;
                Effects::default()
            }
            Err(Refusal::NotRecognised) => Effects::default(),
            Err(Refusal::ListDeleted) => self.forget_list(list_id),
            Err(Refusal::ReadOnly) => {
                self.full_round_owed |= !mutations.is_empty();
                let cursors_changed = self.cursors.remove(&list_id).is_some();
                Effects {
                    cursors_changed,
                    ..self.fail(mutations)
                }
            }
            Err(Refusal::Final) => self.fail(mutations),
        }
    }

    /// Take changes that can never sync out of the queue.
    fn fail(&mut self, mutations: Vec<Mutation>) -> Effects {
        self.queue.retain(|m| !mutations.contains(m));
        Effects {
            failed: mutations,
            ..self.effects(BTreeSet::new())
        }
    }

    fn apply_from_server(&mut self, mutation: &Mutation, touched: &mut BTreeSet<Uuid>) {
        let target = (mutation.list_id(), mutation.target_id());
        match mutation {
            Mutation::ItemDelete { .. } => {
                self.deleted.insert(target);
            }
            Mutation::ItemAdd(_) if self.deleted.contains(&target) => return,
            _ => {}
        }
        self.apply(mutation, touched);
    }

    /// The one way a change reaches the lists and items, wherever it came from. A deleted list
    /// takes its items along.
    fn apply(&mut self, mutation: &Mutation, touched: &mut BTreeSet<Uuid>) {
        mutation.apply_to_lists(&mut self.lists);
        mutation.apply_to_items(&mut self.items);
        touched.insert(mutation.target_id());
        if let Mutation::ListDelete(list_id) = mutation {
            touched.extend(self.items.iter().filter(|i| i.list_id == *list_id).map(|i| i.id));
            self.items.retain(|i| i.list_id != *list_id);
        }
    }

    /// Merge the server's current state of one list, and drop local items of that list the server
    /// no longer has unless a queued change still refers to them.
    fn apply_snapshot(&mut self, mut snapshot: Snapshot, read_only: bool, touched: &mut BTreeSet<Uuid>) {
        let list_id = snapshot.list.id;
        snapshot.items.retain(|i| !self.deleted.contains(&(list_id, i.id)));
        touched.insert(list_id);
        touched.extend(self.items.iter().filter(|i| i.list_id == list_id).map(|i| i.id));
        touched.extend(snapshot.items.iter().map(|i| i.id));
        if read_only {
            self.lists.retain(|l| l.id != list_id);
        }
        self.lists = shared::merge_lists_lww(std::mem::take(&mut self.lists), vec![snapshot.list]);

        let on_server: BTreeSet<Uuid> = snapshot.items.iter().map(|i| i.id).collect();
        let queued: BTreeSet<Uuid> = self.queue.iter().map(Mutation::target_id).collect();
        self.items
            .retain(|i| i.list_id != list_id || (!read_only && (on_server.contains(&i.id) || queued.contains(&i.id))));
        self.items = shared::merge_items_lww(std::mem::take(&mut self.items), snapshot.items);
    }

    /// What storage and the UI need to follow, read off the resulting state: a change that lost
    /// against a newer one must not be stored either.
    fn effects(&mut self, touched: BTreeSet<Uuid>) -> Effects {
        let mut effects = Effects::default();
        for id in touched {
            let list = self.lists.iter().find(|l| l.id == id);
            let item = self.items.iter().find(|i| i.id == id);
            effects.save.lists.extend(list.cloned());
            effects.save.items.extend(item.cloned());
            if list.is_none() && item.is_none() {
                effects.save.gone.push(id);
            }
        }
        effects.lists_changed = !effects.save.lists.is_empty() || !effects.save.gone.is_empty();
        effects.items_changed = !effects.save.items.is_empty() || !effects.save.gone.is_empty();
        effects.queue = QueueChange::between(&self.stored_queue, &self.queue);
        self.stored_queue.clone_from(&self.queue);
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::ItemField;

    fn set_complete(item: &Item, completed: bool, updated_at: i64) -> Mutation {
        Mutation::ItemSet {
            id: item.id,
            list_id: item.list_id,
            field: ItemField::Completed(completed),
            updated_at,
        }
    }

    fn holding(item: &Item) -> SyncCore {
        let mut core = SyncCore::default();
        let _ = core.restore(Stored {
            items: vec![item.clone()],
            ..Stored::default()
        });
        core
    }

    #[test]
    fn a_late_echo_neither_undoes_nor_dequeues_a_newer_local_edit() {
        let item = Item::new_with_timestamp(Uuid::now_v7(), "Milk", "a0", 1);
        let mut core = holding(&item);
        let (earlier, later) = (set_complete(&item, true, 10), set_complete(&item, false, 20));
        let _ = core.edit(earlier.clone());
        let _ = core.edit(later.clone());
        let effects = core.announced(&earlier, 1);
        assert_eq!(effects.save.items, core.items(), "storage gets the merged item");
        assert!(!core.items()[0].completed);
        assert_eq!(core.queue(), std::slice::from_ref(&later));
        let _ = core.announced(&later, 2);
        assert!(core.queue().is_empty());
    }

    #[test]
    fn a_newer_edit_replaces_the_queued_one_of_the_same_field_only() {
        let item = Item::new_with_timestamp(Uuid::now_v7(), "Milk", "a0", 1);
        let mut core = holding(&item);
        let first = set_complete(&item, true, 10);
        let delete = Mutation::ItemDelete {
            id: item.id,
            list_id: item.list_id,
        };
        let second = set_complete(&item, false, 20);
        for m in [&first, &delete, &second] {
            let _ = core.edit(m.clone());
        }
        assert_eq!(core.queue(), [delete, second]);
    }

    #[test]
    fn a_request_carries_one_lists_changes_in_dependency_order() {
        let (list, other) = (List::new("a", "a0", false), List::new("b", "a1", false));
        let item = Item::new_with_timestamp(list.id, "Milk", "a0", 1);
        let mut core = SyncCore::default();
        let (add_list, add_item) = (Mutation::ListAdd(list.clone()), Mutation::ItemAdd(item));
        for m in [&add_item, &Mutation::ListAdd(other), &add_list] {
            let _ = core.edit(m.clone());
        }
        let (request, _) = core.request(list.id, false);
        assert_eq!(request.mutations, [add_list, add_item]);
    }

    #[test]
    fn a_late_add_does_not_undo_a_deletion_the_server_confirmed() {
        let gone = Item::new_with_timestamp(Uuid::now_v7(), "gone", "a0", 1);
        let (id, list_id) = (gone.id, gone.list_id);
        let mut core = holding(&gone);
        let add = Mutation::ItemAdd(gone);
        let _ = core.announced(&Mutation::ItemDelete { id, list_id }, 5);
        let _ = core.announced(&add, 4);
        assert!(core.items().is_empty());

        let elsewhere = Item {
            id,
            ..Item::new_with_timestamp(Uuid::now_v7(), "elsewhere", "a0", 1)
        };
        let _ = core.announced(&Mutation::ItemAdd(elsewhere), 1);
        assert_eq!(core.items().len(), 1, "the id only counts in its own list");
    }

    #[test]
    fn changing_the_stored_queue_keeps_what_other_tabs_put_there() {
        let list = Uuid::now_v7();
        let [ours, theirs, new] = ["ours", "theirs", "new"].map(|t| Mutation::ItemAdd(Item::new(list, t, "a0")));
        let change = QueueChange {
            removed: vec![ours.clone()],
            added: vec![new.clone()],
        };
        assert_eq!(change.apply_to(vec![ours, theirs.clone()]), [theirs, new]);
    }
}
