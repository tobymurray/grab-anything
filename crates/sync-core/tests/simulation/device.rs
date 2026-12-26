//! What `ItemStore` and the browser do around the core: storage, the WebSocket and HTTP.

use backend::state::AppliedMutation;
use shared::{Item, List, Mutation, SyncResponse};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use sync_core::{Access, Cursors, Effects, QueueChange, Refusal, Request, Save, Scope, Stored, SyncCore};
use tokio::sync::broadcast::Receiver;
use uuid::Uuid;

pub struct Device {
    pub online: bool,
    pub clock: i64,
    pub disk: Disk,
    pub tabs: Vec<Tab>,
    /// Shared by the tabs at once; how they really pass tokens on is not simulated.
    pub tokens: BTreeMap<Uuid, String>,
    /// Items and lists deleted by this device's user.
    pub deleted_here: BTreeSet<Uuid>,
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

/// A write to IndexedDB that has not happened yet. A tab's writes happen in order, and are lost
/// with the tab.
#[derive(Debug, Clone)]
pub enum Write {
    Save(Save),
    Queue(QueueChange),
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
}

pub struct Socket {
    /// Presented when connecting.
    pub tokens: BTreeMap<Uuid, String>,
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
        answer: Option<Result<SyncResponse, Refusal>>,
    },
}

impl Disk {
    pub fn write(&mut self, write: Write) {
        match write {
            Write::Save(save) => {
                self.lists.extend(save.lists.into_iter().map(|l| (l.id, l)));
                self.items.extend(save.items.into_iter().map(|i| (i.id, i)));
                for id in save.gone {
                    self.lists.remove(&id);
                    self.items.remove(&id);
                }
            }
            Write::Queue(change) => self.queue = change.apply_to(std::mem::take(&mut self.queue)),
        }
    }

    pub fn load(&self, cursors: Cursors) -> Stored {
        let mut queue = self.queue.clone();
        queue.extend(self.journal.iter().filter(|m| !self.queue.contains(m)).cloned());
        Stored {
            lists: self.lists.values().cloned().collect(),
            items: self.items.values().cloned().collect(),
            queue,
            cursors,
        }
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
            deleted_here: BTreeSet::new(),
        }
    }

    pub fn open_tab(&mut self) -> Tab {
        Tab {
            loading: Some(self.disk.cursors.clone()),
            ..Tab::default()
        }
    }

    /// Same as `ItemStore::perform`.
    pub fn perform(&mut self, tab: usize, effects: Effects) {
        let t = &mut self.tabs[tab];
        if !effects.queue.is_empty() {
            self.disk.journal = effects.queue.apply_to(std::mem::take(&mut self.disk.journal));
            t.writes.push_back(Write::Queue(effects.queue));
        }
        if !effects.save.is_empty() {
            t.writes.push_back(Write::Save(effects.save));
        }
        if effects.cursors_changed {
            self.disk.cursors = t.core.cursors().clone();
        }
        if let Some(mutation) = effects.send
            && t.is_subscribed(mutation.list_id())
        {
            t.outbox.push_back(mutation);
        }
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

    /// Like `ItemStore`, start over when the set of tokens changes.
    pub fn reconnect_all(&mut self) {
        for t in &mut self.tabs {
            t.socket = None;
        }
    }

    /// Same as `ItemStore::run_sync` and `sync_round`, one request at a time.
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
            if let Some(token) = self.tokens.get(&list_id).cloned() {
                return self.sync_list(tab, list_id, token);
            }
            if let Some(list) = t.core.list_to_register(list_id) {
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
                    self.tokens.insert(list.id, token.clone());
                    self.reconnect_all();
                    return self.sync_list(tab, list.id, token);
                }
                Some(Err(Refusal::ListDeleted)) => self.feed(tab, |c| c.forget_list(list.id)),
                _ => {}
            },
            Flight::Sync { token, request, answer } => {
                let answer = answer.filter(|_| !lose).unwrap_or(Err(Refusal::Retry));
                if self.tokens.get(&request.list_id) == Some(&token) {
                    self.feed(tab, |c| c.answered(request, answer, false));
                } else {
                    self.tabs[tab].core.owe_full_round();
                }
            }
        }
        self.next_request(tab);
    }
}

/// The first token of a list made here. The real one is random, and stored before it is used.
pub fn claim(list_id: Uuid) -> String {
    format!("claim-{}", list_id.simple())
}

impl Tab {
    pub fn is_subscribed(&self, list_id: Uuid) -> bool {
        self.socket.as_ref().is_some_and(|s| s.subscribed.contains(&list_id))
    }
}
