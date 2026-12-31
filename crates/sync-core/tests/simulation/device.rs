//! What `ItemStore` and the browser do around the core: storage, the WebSocket and HTTP.

use crate::server::SyncError;
use backend::state::AppliedMutation;
use shared::{Item, List, Mutation, SyncResponse};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use sync_core::{
    Access, Cursors, Effects, QueueChange, Refusal, Request, Save, Scope, Stored, SyncCore, lower_cursors,
};
use tokio::sync::broadcast::Receiver;
use uuid::Uuid;

pub struct Device {
    pub online: bool,
    pub clock: i64,
    pub disk: Disk,
    pub tabs: Vec<Tab>,
    /// Shared by the tabs at once; how they really pass tokens on is not simulated.
    /// The last of a list's tokens is the one in use.
    pub tokens: BTreeMap<Uuid, Vec<String>>,
    /// Lists this device made or joined.
    pub had: BTreeSet<Uuid>,
    /// Items and lists deleted by this device's user.
    pub deleted_here: BTreeSet<Uuid>,
    /// Applied by the server for a connection that closed since, but not announced yet.
    pub unannounced: Vec<(i64, Mutation)>,
    /// Given up because the server refused them.
    pub failed: Vec<Mutation>,
}

/// IndexedDB (`lists`, `items`, `queue`) and localStorage (`journal`, `cursors`).
#[derive(Default, Debug)]
pub struct Disk {
    pub lists: BTreeMap<Uuid, List>,
    pub items: BTreeMap<Uuid, Item>,
    pub queue: Vec<Mutation>,
    pub journal: Vec<Mutation>,
    pub cursors: Cursors,
}

/// A write to IndexedDB that has not happened yet; a tab's writes happen in order, and are lost
/// with it.
#[derive(Debug, Clone)]
pub struct Write {
    pub save: Save,
    pub queue: QueueChange,
}

#[derive(Default)]
pub struct Tab {
    pub core: SyncCore,
    /// The stored cursors, read when the tab opened; its rows are read later.
    pub loading: Option<Cursors>,
    pub writes: VecDeque<Write>,
    pub socket: Option<Socket>,
    /// Outlives a connection.
    pub outbox: VecDeque<Mutation>,
    pub round: Option<Round>,
    /// Lists this tab dropped: in the app each tab has its own copy of the tokens, so one that did not
    /// drop the list still hears that it is gone.
    pub forgotten: BTreeSet<Uuid>,
    /// Items the server has told it are deleted, with their lists.
    pub told_deleted: BTreeSet<(Uuid, Uuid)>,
}

pub struct Socket {
    /// Presented when connecting.
    pub tokens: BTreeMap<Uuid, Vec<String>>,
    /// Set once the server has checked the tokens.
    pub feed: Option<Receiver<AppliedMutation>>,
    pub incoming: VecDeque<Frame>,
    /// Set once the acknowledgement has arrived.
    pub subscribed: BTreeSet<Uuid>,
    /// Applied by the server for this connection, but not announced yet.
    pub unannounced: Option<(i64, Mutation)>,
}

#[derive(Debug)]
pub enum Frame {
    AuthAck(BTreeSet<Uuid>),
    Mutated(i64, Mutation),
    ResyncRequired,
}

pub struct Round {
    pub targets: VecDeque<Uuid>,
    pub flight: Option<Flight>,
}

pub enum Flight {
    Register {
        list: List,
        answer: Option<Result<(), Refusal>>,
    },
    Sync {
        token: String,
        request: Request,
        answer: Option<Result<SyncResponse, SyncError>>,
    },
}

impl Disk {
    pub fn write(&mut self, write: Write) {
        let Write { save, queue } = write;
        if let Some(list_id) = save.whole_list {
            self.items.retain(|_, i| i.list_id != list_id);
        }
        self.lists.extend(save.lists.into_iter().map(|l| (l.id, l)));
        self.items.extend(save.items.into_iter().map(|i| (i.id, i)));
        for id in save.gone {
            self.lists.remove(&id);
            self.items.remove(&id);
        }
        // EXCLUDED: the rows are one IndexedDB transaction, but the cursors are in
        // localStorage. A tab that is behind another and closes between the two leaves the
        // cursor too high.
        for change in save.cursors {
            change.apply_to(&mut self.cursors);
        }
        self.queue = queue.apply_to(std::mem::take(&mut self.queue));
        self.journal = queue.apply_to(std::mem::take(&mut self.journal));
    }
}

impl Device {
    pub fn new(clock: i64) -> Self {
        Self {
            online: true,
            clock,
            disk: Disk::default(),
            tabs: Vec::new(),
            tokens: BTreeMap::new(),
            had: BTreeSet::new(),
            deleted_here: BTreeSet::new(),
            unannounced: Vec::new(),
            failed: Vec::new(),
        }
    }

    pub fn load(&self, cursors: &Cursors) -> Stored {
        let disk = &self.disk;
        let mut queue = disk.queue.clone();
        queue.extend(disk.journal.iter().filter(|m| !disk.queue.contains(m)).cloned());
        Stored {
            lists: disk.lists.values().cloned().collect(),
            items: disk.items.values().cloned().collect(),
            queue,
            cursors: lower_cursors(cursors, &disk.cursors),
            with_access: self.tokens.keys().copied().collect(),
        }
    }

    /// The state a tab would start with now.
    pub fn stored_state(&self) -> SyncCore {
        let mut core = SyncCore::default();
        let _ = core.restore(self.load(&self.disk.cursors));
        core
    }

    pub fn open_tab(&mut self) -> Tab {
        Tab {
            loading: Some(self.disk.cursors.clone()),
            ..Tab::default()
        }
    }

    /// Stands in for `ItemStore::perform`.
    pub fn perform(&mut self, tab: usize, effects: Effects) {
        let t = &mut self.tabs[tab];
        if !effects.save.is_empty() || !effects.queue.is_empty() {
            self.disk.journal = effects.queue.add_to(std::mem::take(&mut self.disk.journal));
            t.writes.push_back(Write {
                save: effects.save,
                queue: effects.queue,
            });
        }
        if let Some(mutation) = effects.send
            && t.is_subscribed(mutation.list_id())
        {
            t.outbox.push_back(mutation);
        }
        t.forgotten.extend(effects.forgotten);
        if let Some(list_id) = effects.forgotten
            && self.tokens.remove(&list_id).is_some()
        {
            self.reconnect_all();
        }
        if effects.catch_up {
            self.start_round(tab, Scope::AllKnownLists);
        }
    }

    pub fn feed(&mut self, tab: usize, event: impl FnOnce(&mut SyncCore) -> Effects) {
        let effects = event(&mut self.tabs[tab].core);
        self.perform(tab, effects);
    }

    fn best_token(&self, list_id: Uuid) -> Option<String> {
        self.tokens.get(&list_id)?.last().cloned()
    }

    /// Only the handshake presents the tokens.
    pub fn reconnect_all(&mut self) {
        for t in 0..self.tabs.len() {
            self.close_socket(t);
        }
    }

    /// EXCLUDED: when a connection closes, the handler can be stopped between applying a change and
    /// announcing it. Others then miss the change until the next one. That is for the server to fix.
    pub fn close_socket(&mut self, tab: usize) {
        let socket = self.tabs[tab].socket.take();
        self.unannounced.extend(socket.and_then(|s| s.unannounced));
    }

    /// Stands in for `ItemStore::run_sync` and `sync_round`, one request at a time.
    pub fn start_round(&mut self, tab: usize, scope: Scope) {
        let access = Access {
            usable: self.tokens.keys().copied().collect(),
            ..Access::default()
        };
        let t = &mut self.tabs[tab];
        if let Some(targets) = t.core.begin_round(scope, &access) {
            t.round = Some(Round {
                targets: targets.into(),
                flight: None,
            });
            self.next_request(tab);
        }
    }

    pub fn next_request(&mut self, tab: usize) {
        loop {
            let t = &mut self.tabs[tab];
            let Some(round) = &mut t.round else { return };
            round.flight = None;
            let Some(list_id) = round.targets.pop_front() else {
                t.round = None;
                t.core.end_round();
                return;
            };
            if let Some(token) = self.best_token(list_id) {
                return self.sync_list(tab, list_id, token);
            }
            let t = &mut self.tabs[tab];
            if let (Some(round), Some(list)) = (&mut t.round, t.core.list_to_register(list_id)) {
                round.flight = Some(Flight::Register { list, answer: None });
                return;
            }
        }
    }

    fn sync_list(&mut self, tab: usize, list_id: Uuid, token: String) {
        let (request, effects) = self.tabs[tab].core.request(list_id, false);
        self.perform(tab, effects);
        if let Some(round) = &mut self.tabs[tab].round {
            round.flight = Some(Flight::Sync {
                token,
                request,
                answer: None,
            });
        }
    }

    /// The request in flight fails, or its answer arrives if there is one.
    pub fn finish_request(&mut self, tab: usize, lose: bool) {
        let Some(flight) = self.tabs[tab].round.as_mut().and_then(|r| r.flight.take()) else {
            return;
        };
        match flight {
            Flight::Register { list, answer } => match answer.filter(|_| !lose) {
                Some(Ok(())) => {
                    let token = claim(list.id);
                    self.tokens.insert(list.id, vec![token.clone()]);
                    self.reconnect_all();
                    return self.sync_list(tab, list.id, token);
                }
                Some(Err(Refusal::ListDeleted)) => self.feed(tab, |c| c.forget_list(list.id)),
                _ => {}
            },
            Flight::Sync { token, request, answer } => {
                let lost = Err(SyncError::Refused(Refusal::Retry));
                let answer = answer.filter(|_| !lose).unwrap_or(lost);
                let list_id = request.list_id;
                let held = self.best_token(list_id);
                let dropped_elsewhere = held.is_none() && !self.tabs[tab].forgotten.contains(&list_id);
                if held.as_ref() != Some(&token) && !dropped_elsewhere {
                    self.tabs[tab].core.owe_full_round();
                    return self.next_request(tab);
                }
                let answer = match answer {
                    Ok(response) => {
                        let told = &mut self.tabs[tab].told_deleted;
                        if response.reset {
                            told.retain(|(list, _)| *list != list_id);
                        }
                        told.extend(response.mutations.iter().filter_map(deleted_item));
                        Ok(response)
                    }
                    Err(SyncError::Refused(refusal)) => Err(refusal),
                    Err(SyncError::TokenRevoked) if dropped_elsewhere => Err(Refusal::NoAccess),
                    Err(SyncError::TokenRevoked) => {
                        self.tokens.entry(list_id).or_default().retain(|t| *t != token);
                        if let Some(round) = &mut self.tabs[tab].round {
                            round.targets.push_front(list_id);
                        }
                        return self.next_request(tab);
                    }
                };
                let no_access = matches!(answer, Err(Refusal::NoAccess));
                let t = &mut self.tabs[tab];
                let effects = t.core.answered(request, answer, false);
                if effects.again
                    && let Some(round) = &mut t.round
                {
                    round.targets.push_front(list_id);
                }
                if !no_access {
                    self.failed.extend(effects.failed.iter().cloned());
                }
                self.perform(tab, effects);
            }
        }
        self.next_request(tab);
    }
}

/// The first token of a list made here; the real one is random.
pub fn claim(list_id: Uuid) -> String {
    format!("claim-{}", list_id.simple())
}

pub fn deleted_item(mutation: &Mutation) -> Option<(Uuid, Uuid)> {
    matches!(mutation, Mutation::ItemDelete { .. }).then(|| (mutation.list_id(), mutation.target_id()))
}

impl Tab {
    pub fn is_subscribed(&self, list_id: Uuid) -> bool {
        self.socket.as_ref().is_some_and(|s| s.subscribed.contains(&list_id))
    }
}
