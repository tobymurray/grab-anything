//! The client's sync state and rules, without the browser: events go in, and the [`Effects`]
//! to carry out come back.

mod effects;

pub use effects::{CursorChange, Effects, QueueChange, Save};

use shared::{Item, List, Mutation, Snapshot, SyncResponse};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Per-list position in the server's numbering of changes (`list_seq`); a list without one needs a
/// snapshot.
pub type Cursors = BTreeMap<Uuid, i64>;

/// What this device's storage held when the tab started.
#[derive(Debug, Default)]
pub struct Stored {
    pub lists: Vec<List>,
    pub items: Vec<Item>,
    pub queue: Vec<Mutation>,
    /// See [`lower_cursors`].
    pub cursors: Cursors,
    /// The lists it holds a token for.
    pub with_access: BTreeSet<Uuid>,
}

/// The cursors that hold for rows read in between: another tab may be saving meanwhile, which can
/// put back an older row as well as a newer one.
pub fn lower_cursors(before_rows: &Cursors, after_rows: &Cursors) -> Cursors {
    let both = before_rows
        .iter()
        .filter_map(|(id, a)| Some((*id, *a.min(after_rows.get(id)?))));
    both.collect()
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
    /// No answer, a fault of the server, or an answer that is not the server's: try again.
    Retry,
    ListDeleted,
    /// The server does not know the token, and may never: ask again only when everything is synced.
    NotRecognised,
    /// The token only grants read access.
    ReadOnly,
    /// The token will never open the list again, or never did.
    NoAccess,
    /// One of the changes can never be applied; those before it were.
    Invalid,
    /// All of it at once is too much.
    TooLarge,
}

impl Refusal {
    /// What an HTTP error says; without an `errcode` nobody has judged the changes (`API.md`, Errors).
    pub fn from_http(status: u16, errcode: Option<&str>) -> Self {
        match errcode {
            // A sync of a list that the same request deleted is answered with `NOT_FOUND`.
            Some("LIST_DELETED" | "NOT_FOUND") => Self::ListDeleted,
            Some("TOKEN_UNKNOWN") => Self::NotRecognised,
            Some("TOKEN_REVOKED" | "TOKEN_EXPIRED" | "LIST_TAKEN") => Self::NoAccess,
            Some("INSUFFICIENT_PERMISSION") => Self::ReadOnly,
            Some("BAD_REQUEST" | "FORBIDDEN") => Self::Invalid,
            _ if status == 413 => Self::TooLarge,
            _ => Self::Retry,
        }
    }
}

/// The entities an event may have changed, each with its list.
type Touched = BTreeSet<(Uuid, Uuid)>;

#[derive(Debug, Default)]
pub struct SyncCore {
    lists: Vec<List>,
    items: Vec<Item>,
    /// Local changes the server has not confirmed.
    queue: Vec<Mutation>,
    /// The part of the stored queue that this tab knows about.
    stored_queue: Vec<Mutation>,
    cursors: Cursors,
    /// Items the server has said are deleted, each with its list, since a message it sent before a
    /// deletion can arrive after it and still carry the item; not our own unsent deletions, which the
    /// server may refuse.
    deleted: BTreeSet<(Uuid, Uuid)>,
    /// The highest number announced for each list, which can be past its cursor.
    announced: Cursors,
    /// The cursors this tab last read from storage or had it save.
    stored_cursors: Cursors,
    /// Highest `updated_at` this tab has stamped, so stamps never go backwards.
    last_stamp: i64,
    restored: bool,
    round_running: bool,
    /// Set when a full round was wanted but could not run, or a list failed with a
    /// retriable error; the next round then syncs every known list.
    full_round_owed: bool,
    /// How many of a list's changes to send at once, while looking for the one that got a request refused.
    batch: BTreeMap<Uuid, usize>,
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

    /// Take in what storage held, keeping changes made before it was read.
    pub fn restore(&mut self, stored: Stored) -> Effects {
        self.stored_cursors = stored.cursors.clone();
        self.cursors = stored.cursors;
        // The cursor of a list that is no longer stored would hide the list's items.
        self.cursors.retain(|id, _| stored.lists.iter().any(|l| l.id == *id));
        self.lists = shared::merge_lists_lww(stored.lists, std::mem::take(&mut self.lists));
        self.items = shared::merge_items_lww(stored.items, std::mem::take(&mut self.items));
        self.queue = stored.queue;
        Mutation::sort_by_dependency(&mut self.queue);
        self.stored_queue = self.queue.clone();
        self.restored = true;
        let mut touched = Touched::new();
        for m in self.queue.clone() {
            self.apply(&m, &mut touched);
        }
        self.drop_leftovers(&stored.with_access, &mut touched);
        Effects {
            lists_changed: true,
            items_changed: true,
            ..self.effects(touched)
        }
    }

    /// Drop what a closed tab left behind of a list this device has lost since, but not of one it can
    /// still reach, which may only be missing because saving it was interrupted.
    fn drop_leftovers(&mut self, with_access: &BTreeSet<Uuid>, touched: &mut Touched) {
        let deletions = self.queue.iter().filter(|m| matches!(m, Mutation::ListDelete(_)));
        let mut known = with_access.clone();
        known.extend(self.lists.iter().map(|l| l.id));
        known.extend(deletions.map(Mutation::list_id));
        self.queue.retain(|m| known.contains(&m.list_id()));
        let lost = self.items.extract_if(.., |i| !known.contains(&i.list_id));
        touched.extend(lost.map(|i| (i.list_id, i.id)));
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

    /// A change made on this device; an invalid one has no effects.
    pub fn edit(&mut self, mutation: Mutation) -> Effects {
        if mutation.validate().is_err() {
            return Effects::default();
        }
        let mut touched = Touched::new();
        self.apply(&mutation, &mut touched);
        self.queue.retain(|m| !m.equals_for_dedup(&mutation));
        self.queue.push(mutation.clone());
        Effects {
            send: Some(mutation),
            ..self.effects(touched)
        }
    }

    /// Delete a list for everyone, and drop its unsent changes, which the server would refuse.
    pub fn delete_list(&mut self, list_id: Uuid) -> Effects {
        self.queue.retain(|m| m.list_id() != list_id);
        self.edit(Mutation::ListDelete(list_id))
    }

    /// Drop this device's copy of a list, with everything known about it.
    pub fn forget_list(&mut self, list_id: Uuid) -> Effects {
        let mut touched = Touched::new();
        self.apply(&Mutation::ListDelete(list_id), &mut touched);
        self.queue.retain(|m| m.list_id() != list_id);
        self.cursors.remove(&list_id);
        self.batch.remove(&list_id);
        Effects {
            forgotten: Some(list_id),
            ..self.effects(touched)
        }
    }

    /// Make the list's next sync start from a snapshot.
    pub fn forget_cursor(&mut self, list_id: Uuid) -> Effects {
        self.cursors.remove(&list_id);
        self.effects(Touched::new())
    }

    /// Queue changes again that the server had refused.
    pub fn requeue(&mut self, mutations: impl IntoIterator<Item = Mutation>) -> Effects {
        self.queue.extend(mutations);
        self.effects(Touched::new())
    }

    /// A change the server announced over the WebSocket, as number `seq` of its list.
    pub fn announced(&mut self, mutation: &Mutation, seq: i64) -> Effects {
        let list_id = mutation.list_id();
        if matches!(mutation, Mutation::ListDelete(_)) {
            return self.forget_list(list_id);
        }
        let cursor = self.cursors.get(&list_id).copied();
        // Only a deletion cannot have been undone since: an add could bring back a deleted item, or leave
        // the queue before the server answers it with the deletion.
        if cursor.is_some_and(|c| seq <= c) && !matches!(mutation, Mutation::ItemDelete { .. }) {
            return Effects::default();
        }
        if cursor.is_some_and(|c| seq == c + 1) {
            self.cursors.insert(list_id, seq);
        }
        let heard = self.announced.entry(list_id).or_default();
        *heard = seq.max(*heard);
        // While the add of its item is unconfirmed, a change may have been applied to nothing.
        let target = mutation.target_id();
        let add_queued = |m: &Mutation| matches!(m, Mutation::ItemAdd(i) if i.id == target);
        if matches!(mutation, Mutation::ItemAdd(_)) || !self.queue.iter().any(add_queued) {
            self.queue.retain(|m| !mutation.settles(m));
        }
        let mut touched = Touched::new();
        self.apply_from_server(mutation, &mut touched);
        self.apply_queued_deletions(&mut touched);
        Effects {
            catch_up: cursor.is_some_and(|c| seq > c + 1),
            ..self.effects(touched)
        }
    }

    /// The lists to sync now, in a round that must end with [`Self::end_round`], or `None` if no round
    /// can or need run.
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

    /// What to register with the server for a list this device has no token for, even a deleted one:
    /// an earlier registration may have got through unanswered.
    pub fn list_to_register(&self, list_id: Uuid) -> Option<List> {
        let queued = self.queue.iter().find_map(|m| match m {
            Mutation::ListAdd(l) if l.id == list_id => Some(l.clone()),
            Mutation::ListDelete(id) if *id == list_id => Some(List {
                id: list_id,
                name: String::new(),
                created_at: 0,
                updated_at: 0,
                position: shared::fractional::first_key(),
                is_default: false,
            }),
            _ => None,
        });
        self.lists.iter().find(|l| l.id == list_id).cloned().or(queued)
    }

    pub fn end_round(&mut self) {
        self.round_running = false;
    }

    /// Have the next round sync every known list.
    pub fn owe_full_round(&mut self) {
        self.full_round_owed = true;
    }

    /// The next request for a list; changes queued before it became read-only fail here, and the
    /// snapshot asked for then undoes them locally.
    pub fn request(&mut self, list_id: Uuid, read_only: bool) -> (Request, Effects) {
        let mut mutations: Vec<Mutation> = self.queue.iter().filter(|m| m.list_id() == list_id).cloned().collect();
        Mutation::sort_by_dependency(&mut mutations);
        let mut effects = Effects::default();
        if read_only && !mutations.is_empty() {
            self.cursors.remove(&list_id);
            effects = self.fail(std::mem::take(&mut mutations));
        }
        if let Some(batch) = self.batch.get(&list_id) {
            mutations.truncate(*batch);
        }
        let since = self.cursors.get(&list_id).copied();
        let request = Request {
            list_id,
            mutations,
            since,
        };
        (request, effects)
    }

    /// The server's answer to `request`; a snapshot replaces a read-only list, which has no local
    /// changes worth keeping.
    pub fn answered(&mut self, request: Request, answer: Result<SyncResponse, Refusal>, read_only: bool) -> Effects {
        let Request { list_id, mutations, .. } = request;
        match answer {
            Ok(response) if response.mutations.contains(&Mutation::ListDelete(list_id)) => self.forget_list(list_id),
            Ok(response) => {
                self.queue.retain(|m| !mutations.contains(m));
                let mut touched = Touched::new();
                let whole_list = response.snapshot.is_some().then_some(list_id);
                // A snapshot older than what was announced meanwhile has undone it.
                self.full_round_owed |= self.announced.get(&list_id) > Some(&response.cursor);
                if response.reset {
                    // The server may have been restored from a backup: one that still has the items, and
                    // numbers its changes from lower down.
                    self.deleted.retain(|(list, _)| *list != list_id);
                    self.announced.remove(&list_id);
                }
                if let Some(snapshot) = response.snapshot {
                    self.apply_snapshot(snapshot, read_only, &mut touched);
                }
                for m in &response.mutations {
                    self.apply_from_server(m, &mut touched);
                }
                self.apply_queued_deletions(&mut touched);
                let unsent_add = |m: &Mutation| m.list_id() == list_id && matches!(m, Mutation::ItemAdd(_));
                if whole_list.is_some() && self.queue.iter().any(unsent_add) {
                    // The snapshot may lack that item because another tab has sent and deleted it, and a cursor
                    // stored now would hide the deletion after a reload.
                    self.cursors.remove(&list_id);
                    self.full_round_owed = true;
                } else {
                    self.cursors.insert(list_id, response.cursor);
                }
                let mut effects = self.effects(touched);
                effects.save.whole_list = whole_list;
                effects.again = self.batch.contains_key(&list_id) && self.queue.iter().any(|m| m.list_id() == list_id);
                if !effects.again {
                    self.batch.remove(&list_id);
                }
                effects
            }
            Err(Refusal::NotRecognised) => Effects::default(),
            Err(Refusal::ListDeleted) => self.forget_list(list_id),
            Err(Refusal::ReadOnly) => {
                self.full_round_owed |= !mutations.is_empty();
                self.cursors.remove(&list_id);
                self.fail(mutations)
            }
            Err(Refusal::NoAccess) => self.fail(mutations),
            // Halving the request finds the change at fault, so that the others are not lost with it.
            Err(Refusal::Invalid | Refusal::TooLarge) if mutations.len() > 1 => {
                self.batch.insert(list_id, mutations.len() / 2);
                Effects {
                    again: true,
                    ..Effects::default()
                }
            }
            Err(Refusal::Invalid) if !mutations.is_empty() => {
                self.batch.remove(&list_id);
                Effects {
                    again: true,
                    ..self.fail(mutations)
                }
            }
            Err(Refusal::Retry | Refusal::Invalid | Refusal::TooLarge) => {
                self.full_round_owed = true;
                Effects::default()
            }
        }
    }

    /// Take changes that can never sync out of the queue.
    fn fail(&mut self, mutations: Vec<Mutation>) -> Effects {
        self.queue.retain(|m| !mutations.contains(m));
        Effects {
            failed: mutations,
            ..self.effects(Touched::new())
        }
    }

    /// What the server sends can hold something that this device has deleted, but the server not yet.
    fn apply_queued_deletions(&mut self, touched: &mut Touched) {
        let undone = |m: &&Mutation| match m {
            Mutation::ItemDelete { id, list_id } => self.items.iter().any(|i| i.id == *id && i.list_id == *list_id),
            Mutation::ListDelete(id) => {
                self.lists.iter().any(|l| l.id == *id) || self.items.iter().any(|i| i.list_id == *id)
            }
            _ => false,
        };
        let deletions: Vec<Mutation> = self.queue.iter().filter(undone).cloned().collect();
        for m in &deletions {
            self.apply(m, touched);
        }
    }

    fn apply_from_server(&mut self, mutation: &Mutation, touched: &mut Touched) {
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

    /// The one way a change reaches the lists and items; a deleted list takes its items along.
    fn apply(&mut self, mutation: &Mutation, touched: &mut Touched) {
        mutation.apply_to_lists(&mut self.lists);
        mutation.apply_to_items(&mut self.items);
        touched.insert((mutation.list_id(), mutation.target_id()));
        if let Mutation::ListDelete(list_id) = mutation {
            touched.extend(self.items_of(*list_id));
            self.items.retain(|i| i.list_id != *list_id);
        }
    }

    /// Merge the server's current state of one list, and drop local items of that list the server
    /// does not have, unless it has yet to be told of them.
    fn apply_snapshot(&mut self, mut snapshot: Snapshot, read_only: bool, touched: &mut Touched) {
        let list_id = snapshot.list.id;
        snapshot.items.retain(|i| !self.deleted.contains(&(list_id, i.id)));
        touched.insert((list_id, list_id));
        touched.extend(self.items_of(list_id));
        touched.extend(snapshot.items.iter().map(|i| (list_id, i.id)));
        if read_only {
            self.lists.retain(|l| l.id != list_id);
        }
        self.lists = shared::merge_lists_lww(std::mem::take(&mut self.lists), vec![snapshot.list]);

        let on_server: BTreeSet<Uuid> = snapshot.items.iter().map(|i| i.id).collect();
        let adds = self.queue.iter().filter(|m| matches!(m, Mutation::ItemAdd(_)));
        let new: BTreeSet<Uuid> = adds.map(Mutation::target_id).collect();
        self.items
            .retain(|i| i.list_id != list_id || (!read_only && (on_server.contains(&i.id) || new.contains(&i.id))));
        self.items = shared::merge_items_lww(std::mem::take(&mut self.items), snapshot.items);
    }

    fn items_of(&self, list_id: Uuid) -> impl Iterator<Item = (Uuid, Uuid)> {
        let items = self.items.iter().filter(move |i| i.list_id == list_id);
        items.map(move |i| (list_id, i.id))
    }

    /// What storage and the UI need to follow, read off the resulting state: a change that lost
    /// against a newer one must not be stored either.
    fn effects(&mut self, touched: Touched) -> Effects {
        // Two devices can give the same position; the ids make them agree on the order.
        self.lists.sort_by(|a, b| (&a.position, a.id).cmp(&(&b.position, b.id)));
        self.items.sort_by(|a, b| (&a.position, a.id).cmp(&(&b.position, b.id)));
        let mut effects = Effects::default();
        let mut lists: BTreeSet<Uuid> = touched.iter().map(|(list_id, _)| *list_id).collect();
        for (_, id) in touched {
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
        let cursor_in = |cursors: &Cursors, id: &Uuid| cursors.get(id).copied();
        let known = self.stored_cursors.keys().chain(self.cursors.keys());
        lists.extend(known.filter(|id| cursor_in(&self.stored_cursors, id) != cursor_in(&self.cursors, id)));
        effects
            .save
            .cursors
            .extend(lists.into_iter().map(|list_id| CursorChange {
                list_id,
                before: cursor_in(&self.stored_cursors, &list_id),
                after: cursor_in(&self.cursors, &list_id),
            }));
        self.stored_cursors.clone_from(&self.cursors);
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
            with_access: BTreeSet::from([item.list_id]),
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
    fn a_deletion_is_shown_and_a_skipped_number_starts_a_round() {
        let item = Item::new_with_timestamp(Uuid::now_v7(), "Milk", "a0", 1);
        let (id, list_id) = (item.id, item.list_id);
        let mut core = holding(&item);
        core.cursors.insert(list_id, 1);
        let effects = core.announced(&Mutation::ItemDelete { id, list_id }, 2);
        assert!(effects.items_changed && !effects.catch_up);
        assert!(core.announced(&set_complete(&item, true, 5), 4).catch_up);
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
    fn a_round_leaves_out_lost_lists_and_always_asks_about_doubtful_tokens() {
        let [usable, doubtful, lost] = [1, 2, 3].map(Uuid::from_u128);
        let access = Access {
            usable: [usable].into(),
            doubtful: [doubtful].into(),
            lost: [lost].into(),
        };
        let mut core = SyncCore::default();
        let _ = core.restore(Stored::default());
        let _ = core.requeue([Mutation::ListDelete(lost)]);
        assert_eq!(core.begin_round(Scope::PendingOnly, &access), Some(vec![doubtful]));
        core.end_round();
        assert_eq!(
            core.begin_round(Scope::AllKnownLists, &access),
            Some(vec![doubtful, usable])
        );

        let (request, _) = core.request(usable, false);
        let _ = core.answered(request.clone(), Err(Refusal::Retry), false);
        core.end_round();
        let next = core.begin_round(Scope::PendingOnly, &access);
        assert_eq!(next, Some(vec![doubtful, usable]), "the server may answer next time");

        let _ = core.answered(request, Err(Refusal::NotRecognised), false);
        core.end_round();
        let next = core.begin_round(Scope::PendingOnly, &access);
        assert_eq!(next, Some(vec![doubtful]), "the server may never recognise the token");
    }

    #[test]
    fn a_list_that_is_not_stored_is_fetched_whole() {
        let list = Uuid::now_v7();
        let mut core = SyncCore::default();
        let _ = core.restore(Stored {
            cursors: [(list, 5)].into(),
            with_access: [list].into(),
            ..Stored::default()
        });
        assert_eq!(core.request(list, false).0.since, None);
    }

    #[test]
    fn the_lower_of_the_cursors_read_around_the_rows_counts() {
        let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
        let (before, after) = ([(a, 5), (b, 9), (c, 1)].into(), [(a, 7), (b, 8)].into());
        assert_eq!(lower_cursors(&before, &after), [(a, 5), (b, 8)].into());
    }

    #[test]
    fn a_refused_write_or_a_dropped_list_starts_from_a_snapshot_next_time() {
        let item = Item::new_with_timestamp(Uuid::now_v7(), "Milk", "a0", 1);
        let list_id = item.list_id;
        let edit = set_complete(&item, true, 5);
        let mut core = holding(&item);
        let _ = core.edit(edit.clone());
        core.cursors.insert(list_id, 5);
        let (request, _) = core.request(list_id, false);
        let effects = core.answered(request, Err(Refusal::ReadOnly), true);
        assert_eq!(effects.failed, [edit]);
        assert_eq!(core.request(list_id, true).0.since, None);

        core.cursors.insert(list_id, 5);
        let _ = core.forget_list(list_id);
        assert_eq!(core.request(list_id, false).0.since, None);
    }

    #[test]
    fn only_the_change_at_fault_is_given_up() {
        let list_id = Uuid::now_v7();
        let mut core = SyncCore::default();
        let adds: Vec<Mutation> = (0..9)
            .map(|n| Mutation::ItemAdd(Item::new_with_timestamp(list_id, n.to_string(), "a0", 1)))
            .collect();
        let bad = [&adds[2], &adds[7]];
        for m in &adds {
            let _ = core.edit(m.clone());
        }
        let (mut applied, mut failed, mut requests) = (Vec::new(), Vec::new(), 0);
        loop {
            let (request, _) = core.request(list_id, false);
            requests += 1;
            let first_bad = request.mutations.iter().position(|m| bad.contains(&m));
            let answer = match first_bad {
                Some(_) => Err(Refusal::from_http(400, Some("BAD_REQUEST"))),
                None => Ok(SyncResponse {
                    mutations: request.mutations.clone(),
                    cursor: 1,
                    snapshot: None,
                    reset: false,
                    protocol: shared::PROTOCOL_VERSION,
                }),
            };
            applied.extend(request.mutations[..first_bad.unwrap_or(request.mutations.len())].to_vec());
            let effects = core.answered(request, answer, false);
            failed.extend(effects.failed);
            if !effects.again {
                break;
            }
        }
        assert_eq!(failed.iter().collect::<Vec<_>>(), bad);
        assert!(core.queue().is_empty());
        assert!(adds.iter().all(|m| applied.contains(m) != bad.contains(&m)));
        assert!(requests < 20, "{requests} requests");
    }

    #[test]
    fn a_request_that_is_too_large_is_split_and_nothing_given_up() {
        let list_id = Uuid::now_v7();
        let mut core = SyncCore::default();
        for title in ["a", "b"] {
            let _ = core.edit(Mutation::ItemAdd(Item::new_with_timestamp(list_id, title, "a0", 1)));
        }
        let too_large = || Err(Refusal::from_http(413, None));
        let (request, _) = core.request(list_id, false);
        assert!(core.answered(request, too_large(), false).again);
        let (request, _) = core.request(list_id, false);
        assert_eq!(request.mutations.len(), 1);
        let effects = core.answered(request, too_large(), false);
        assert_eq!(effects, Effects::default(), "asked again only in the next round");
        assert_eq!(core.queue().len(), 2);
    }

    #[test]
    fn an_answer_does_not_bring_back_an_item_whose_deletion_is_still_queued() {
        let list = List::new("Groceries", "a0", false);
        let gone = Item::new_with_timestamp(list.id, "gone", "a0", 1);
        let mut core = holding(&gone);
        let add = Mutation::ItemAdd(Item::new_with_timestamp(list.id, "new", "a1", 1));
        let _ = core.edit(add.clone());
        let _ = core.edit(Mutation::ItemDelete {
            id: gone.id,
            list_id: list.id,
        });
        let (request, _) = core.request(list.id, false);
        assert!(core.answered(request, Err(Refusal::Invalid), false).again);
        let (request, _) = core.request(list.id, false);
        assert_eq!(request.mutations, [add]);
        let answer = SyncResponse {
            mutations: vec![Mutation::ItemAdd(gone.clone())],
            cursor: 1,
            snapshot: Some(Snapshot {
                list,
                items: vec![gone.clone()],
            }),
            reset: false,
            protocol: shared::PROTOCOL_VERSION,
        };
        let effects = core.answered(request, Ok(answer), false);
        assert!(!core.items().iter().any(|i| i.id == gone.id));
        assert!(effects.save.gone.contains(&gone.id));
    }

    #[test]
    fn a_reset_while_looking_for_a_refused_change_replaces_the_cursor() {
        let list = List::new("Groceries", "a0", false);
        let items = ["Milk", "Bread"].map(|t| Item::new_with_timestamp(list.id, t, "a0", 1));
        let mut core = holding(&items[0]);
        core.cursors.insert(list.id, 50);
        for item in &items {
            let _ = core.edit(set_complete(item, true, 5));
        }
        let (request, _) = core.request(list.id, false);
        assert!(core.answered(request, Err(Refusal::Invalid), false).again);
        let (request, _) = core.request(list.id, false);
        let answer = SyncResponse {
            mutations: Vec::new(),
            cursor: 47,
            snapshot: Some(Snapshot {
                list: list.clone(),
                items: items.to_vec(),
            }),
            reset: true,
            protocol: shared::PROTOCOL_VERSION,
        };
        assert!(core.answered(request, Ok(answer), false).again);
        assert_eq!(core.request(list.id, false).0.since, Some(47));
    }

    #[test]
    fn only_the_servers_own_verdict_ends_an_edit() {
        for status in [301, 400, 403, 404, 409, 410, 422, 429, 500, 502] {
            assert_eq!(Refusal::from_http(status, None), Refusal::Retry, "{status}");
        }
        for errcode in [
            "DATABASE_ERROR",
            "INTERNAL_ERROR",
            "PROTOCOL_UNSUPPORTED",
            "SOMETHING_NEW",
        ] {
            assert_eq!(Refusal::from_http(400, Some(errcode)), Refusal::Retry, "{errcode}");
        }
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
    fn an_answer_that_ends_with_the_lists_deletion_ends_access_to_it() {
        let list = Uuid::now_v7();
        let mut core = SyncCore::default();
        let _ = core.delete_list(list);
        let (request, _) = core.request(list, false);
        let answer = SyncResponse {
            mutations: vec![Mutation::ListDelete(list)],
            cursor: 5,
            snapshot: None,
            reset: false,
            protocol: shared::PROTOCOL_VERSION,
        };
        let effects = core.answered(request, Ok(answer), false);
        assert_eq!(effects.forgotten, Some(list));
        assert!(core.queue().is_empty() && core.cursors().is_empty());
    }

    #[test]
    fn changing_the_stored_queue_keeps_what_other_tabs_put_there() {
        let list = Uuid::now_v7();
        let [ours, theirs, new] = ["ours", "theirs", "new"].map(|t| Mutation::ItemAdd(Item::new(list, t, "a0")));
        let change = QueueChange {
            removed: vec![ours.clone()],
            added: vec![new.clone()],
        };
        assert_eq!(
            change.apply_to(vec![ours, theirs.clone()]),
            [theirs.clone(), new.clone()]
        );
        let stored = vec![new, theirs];
        assert_eq!(change.apply_to(stored.clone()), stored, "nothing to change");
    }
}
