//! Several devices and one server, moved along one [`Step`] at a time, and what must hold.

use crate::{
    device::{Device, Flight, Frame, Socket, Tab, claim, deleted_item},
    server::{DAY_MS, Server, Trouble},
};
use shared::{Item, ItemField, List, ListField, Mutation, Snapshot, SyncResponse, fractional};
use std::collections::{BTreeMap, BTreeSet};
use sync_core::{Scope, SyncCore};
use uuid::Uuid;

/// The numbers pick one of what is there, counting round; a step with nothing to do does nothing.
#[derive(Debug, Clone)]
pub enum Step {
    Edit {
        device: u8,
        tab: u8,
        edit: Edit,
    },
    /// The device opens a share link, perhaps a second one to the same list.
    Join {
        device: u8,
        list: u8,
    },
    /// The server revokes the token a device uses for a list it has another one for.
    Revoke {
        device: u8,
        list: u8,
    },
    Offline(u8),
    Online(u8),
    /// Move the device's clock, possibly back.
    Clock {
        device: u8,
        by_ms: i32,
    },
    OpenTab(u8),
    CloseTab {
        device: u8,
        tab: u8,
    },
    /// The tab loses the writes it has not made, but for the first `saved`.
    Reload {
        device: u8,
        tab: u8,
        saved: u8,
    },
    /// Let `events` things happen that this tab is waiting for, of one kind.
    Run {
        device: u8,
        tab: u8,
        what: Wait,
        events: u8,
    },
    /// Let everything this tab is waiting for happen.
    CatchUp {
        device: u8,
        tab: u8,
    },
    LoseRequest {
        device: u8,
        tab: u8,
    },
    /// The connection breaks, with `lost` changes sent but not arrived.
    Disconnect {
        device: u8,
        tab: u8,
        lost: u8,
    },
    /// The server's channel overflows and skips `missed` changes.
    Overflow {
        device: u8,
        tab: u8,
        missed: u8,
    },
    /// Requests fail until [`Step::Recover`].
    Trouble(Trouble),
    Recover,
    /// Time passes on the server, which then compacts its log.
    Compact {
        days: u8,
    },
}

/// EXCLUDED: moving a list. Nothing in the app does, and it would not work: a list has one time for
/// its name and its position, so of a rename and a move made on two devices, or offline on one, the
/// server drops the older while its author keeps it. Lists would need a time for each field.
#[derive(Debug, Clone)]
pub enum Edit {
    AddList,
    RenameList(u8),
    DeleteList(u8),
    AddItem(u8),
    Set(u8, Field),
    DeleteItem(u8),
    /// A change of this list that the server refuses, which a user cannot make.
    Unacceptable(u8),
}

#[derive(Debug, Clone, Copy)]
pub enum Field {
    Title,
    Completed,
    Notes,
    Position,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// The stored rows are read.
    Load,
    /// A write to storage happens.
    Disk,
    /// The timer for periodic rounds fires.
    Timer,
    Connect,
    /// The server gets the connection's tokens, or its next change, or announces one.
    ServerReads,
    /// The next message from the server arrives.
    Frame,
    /// The request in flight reaches the server.
    Request,
    /// The answer to it arrives.
    Answer,
}

const EVERYTHING: [Wait; 8] = [
    Wait::Load,
    Wait::Request,
    Wait::Answer,
    Wait::Connect,
    Wait::ServerReads,
    Wait::Frame,
    Wait::Disk,
    Wait::Timer,
];

const START: i64 = 1_000_000_000_000;

pub struct World {
    server: Server,
    devices: Vec<Device>,
    /// The changes users made, with the text of each unique.
    accepted: Vec<Mutation>,
    stamps: BTreeSet<(Uuid, i64)>,
    revoked: BTreeSet<String>,
    unacceptable: Vec<Mutation>,
    made: u32,
    trace: Vec<String>,
}

fn pick<T>(from: &[T], n: u8) -> Option<&T> {
    from.get(n as usize % from.len().max(1))
}

impl World {
    pub async fn new(devices: u8) -> Self {
        let mut world = Self {
            server: Server::new(START).await,
            devices: (0..devices).map(|_| Device::new(START)).collect(),
            accepted: Vec::new(),
            stamps: BTreeSet::new(),
            revoked: BTreeSet::new(),
            unacceptable: Vec::new(),
            made: 0,
            trace: Vec::new(),
        };
        for d in &mut world.devices {
            let tab = d.open_tab();
            d.tabs.push(tab);
        }
        world
    }

    pub async fn run(mut self, steps: &[Step]) -> Result<(), String> {
        let outcome = self.try_run(steps).await;
        outcome.map_err(|e| format!("{e}\n\nWhat happened:\n{}", self.trace.join("\n")))
    }

    async fn try_run(&mut self, steps: &[Step]) -> Result<(), String> {
        for step in steps {
            self.trace.push(format!("{step:?}"));
            self.step(step.clone()).await?;
        }
        self.trace.push("--- everything connects and goes quiet".into());
        self.settle().await?;
        self.check_agreement().await?;
        self.check_nothing_was_lost().await?;
        self.check_only_unacceptable_changes_failed()?;
        self.check_every_list_has_a_cursor()?;
        self.check_repeats_change_nothing()
    }

    fn log(&mut self, line: String) {
        self.trace.push(format!("    {line}"));
    }

    fn locate(&self, device: u8, tab: u8) -> Option<(usize, usize)> {
        let d = device as usize % self.devices.len();
        let tabs = self.devices[d].tabs.len();
        (tabs > 0).then(|| (d, tab as usize % tabs))
    }

    async fn step(&mut self, step: Step) -> Result<(), String> {
        match step {
            Step::Edit { device, tab, edit } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    self.edit(d, t, edit)?;
                }
            }
            Step::Join { device, list } => self.join(device, list).await,
            Step::Revoke { device, list } => {
                let d = device as usize % self.devices.len();
                let good = |t: &&String| !self.revoked.contains(*t);
                let held = self.devices[d].tokens.values();
                let spare: Vec<_> = held.filter(|t| t.iter().filter(good).count() > 1).collect();
                if let Some(token) = pick(&spare, list).and_then(|t| t.last()).cloned() {
                    self.server.revoke(&token).await;
                    self.revoked.insert(token);
                }
            }
            Step::Offline(device) => {
                let d = device as usize % self.devices.len();
                self.devices[d].online = false;
                for t in 0..self.devices[d].tabs.len() {
                    self.disconnect(d, t, 0);
                    self.devices[d].finish_request(t, true);
                }
            }
            Step::Online(device) => {
                let d = device as usize % self.devices.len();
                self.devices[d].online = true;
                for t in 0..self.devices[d].tabs.len() {
                    self.devices[d].start_round(t, Scope::AllKnownLists);
                }
            }
            Step::Clock { device, by_ms } => {
                let d = device as usize % self.devices.len();
                self.devices[d].clock += i64::from(by_ms);
            }
            Step::OpenTab(device) => {
                let d = device as usize % self.devices.len();
                let d = &mut self.devices[d];
                if d.tabs.len() < 2 {
                    let tab = d.open_tab();
                    d.tabs.push(tab);
                }
            }
            Step::CloseTab { device, tab } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    self.disconnect(d, t, 0);
                    self.devices[d].tabs.remove(t);
                }
            }
            Step::Reload { device, tab, saved } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    self.disconnect(d, t, 0);
                    for _ in 0..saved {
                        self.event(d, t, Wait::Disk).await;
                    }
                    self.devices[d].tabs[t] = self.devices[d].open_tab();
                }
            }
            Step::Run {
                device,
                tab,
                what,
                events,
            } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    for _ in 0..events {
                        self.event(d, t, what).await;
                        self.check_tabs(d)?;
                    }
                }
            }
            Step::CatchUp { device, tab } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    self.catch_up(d, t).await?;
                }
            }
            Step::LoseRequest { device, tab } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    self.devices[d].finish_request(t, true);
                }
            }
            Step::Disconnect { device, tab, lost } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    self.disconnect(d, t, lost);
                }
            }
            Step::Overflow { device, tab, missed } => {
                if let Some((d, t)) = self.locate(device, tab) {
                    self.receive(d, t);
                    if let Some(s) = &mut self.devices[d].tabs[t].socket
                        && let Some(first) = s.incoming.iter().position(|f| matches!(f, Frame::Mutated(..)))
                        && missed > 0
                    {
                        let last = s.incoming.len().min(first + missed as usize);
                        s.incoming.drain(first..last);
                        s.incoming.insert(first, Frame::ResyncRequired);
                    }
                }
            }
            Step::Trouble(trouble) => self.server.set_trouble(Some(trouble)).await,
            Step::Recover => self.server.set_trouble(None).await,
            Step::Compact { days } => {
                self.server.now += i64::from(days) * DAY_MS;
                for d in &mut self.devices {
                    d.clock += i64::from(days) * DAY_MS;
                }
                self.server.compact().await;
            }
        }
        for d in 0..self.devices.len() {
            self.check_tabs(d)?;
        }
        Ok(())
    }

    fn new_id(&mut self) -> Uuid {
        self.made += 1;
        Uuid::from_u128(self.made.into())
    }

    /// EXCLUDED: two devices stamping a field of the same item, or a list, with the same millisecond.
    /// Each keeps its own value and the server the first, for good, because a tie never replaces
    /// anything. Breaking ties needs a rule in `shared` and in the server's SQL.
    fn stamp(&mut self, d: usize, t: usize, id: Uuid) -> i64 {
        let device = &mut self.devices[d];
        device.clock += 1;
        loop {
            let at = device.tabs[t].core.stamp(id, device.clock);
            if self.stamps.insert((id, at)) {
                return at;
            }
        }
    }

    fn edit(&mut self, d: usize, t: usize, edit: Edit) -> Result<(), String> {
        let core = &self.devices[d].tabs[t].core;
        let (lists, items) = (core.lists().to_vec(), core.items().to_vec());
        let end = |last: Option<&str>| fractional::key_between(last, None).unwrap();
        let start = |first: Option<&str>| fractional::key_between(None, first).unwrap();
        let mutation = match edit {
            Edit::AddList => {
                let id = self.new_id();
                let at = self.stamp(d, t, id);
                Mutation::ListAdd(List {
                    id,
                    name: format!("list {}", self.made),
                    created_at: at,
                    updated_at: at,
                    position: end(lists.iter().map(|l| l.position.as_str()).max()),
                    is_default: false,
                })
            }
            Edit::RenameList(n) => {
                let Some(list) = pick(&lists, n) else { return Ok(()) };
                self.made += 1;
                Mutation::ListSet {
                    id: list.id,
                    field: ListField::Name(format!("name {}", self.made)),
                    updated_at: self.stamp(d, t, list.id),
                }
            }
            Edit::DeleteList(n) => {
                let Some(list) = pick(&lists, n) else { return Ok(()) };
                Mutation::ListDelete(list.id)
            }
            Edit::AddItem(n) => {
                let Some(list) = pick(&lists, n) else { return Ok(()) };
                let id = self.new_id();
                let position = shared::next_item_position(&items, list.id);
                let at = self.stamp(d, t, id);
                Mutation::ItemAdd(Item {
                    id,
                    ..Item::new_with_timestamp(list.id, format!("item {}", self.made), position, at)
                })
            }
            Edit::Set(n, field) => {
                let Some(item) = pick(&items, n) else { return Ok(()) };
                self.made += 1;
                let siblings = items.iter().filter(|i| i.list_id == item.list_id);
                let text = format!("text {}", self.made);
                Mutation::ItemSet {
                    id: item.id,
                    list_id: item.list_id,
                    field: match field {
                        Field::Title => ItemField::Title(text),
                        Field::Completed => ItemField::Completed(!item.completed),
                        Field::Notes => ItemField::Notes(text),
                        Field::Position => ItemField::Position(start(siblings.map(|i| i.position.as_str()).min())),
                    },
                    updated_at: self.stamp(d, t, item.id),
                }
            }
            Edit::DeleteItem(n) => {
                let Some(item) = pick(&items, n) else { return Ok(()) };
                Mutation::ItemDelete {
                    id: item.id,
                    list_id: item.list_id,
                }
            }
            Edit::Unacceptable(n) => {
                let Some(list) = pick(&lists, n) else { return Ok(()) };
                let refused = Mutation::ItemSet {
                    id: self.new_id(),
                    list_id: list.id,
                    field: ItemField::Title("x".repeat(shared::MAX_TEXT_LEN + 1)),
                    updated_at: 1,
                };
                self.log(format!("device {d} tab {t} queues a change nobody accepts"));
                self.unacceptable.push(refused.clone());
                self.devices[d].feed(t, |c| c.requeue([refused]));
                return Ok(());
            }
        };
        self.log(format!("device {d} tab {t} makes {mutation:?}"));
        self.accepted.push(mutation.clone());
        let device = &mut self.devices[d];
        if let Mutation::ListAdd(list) = &mutation {
            device.had.insert(list.id);
        }
        match mutation {
            Mutation::ListDelete(id) => {
                device.deleted_here.insert(id);
                device.feed(t, |c| c.delete_list(id));
            }
            _ => {
                if matches!(mutation, Mutation::ItemDelete { .. }) {
                    device.deleted_here.insert(mutation.target_id());
                }
                device.feed(t, |c| c.edit(mutation.clone()));
            }
        }
        let core = &device.tabs[t].core;
        let list = core.lists().iter().find(|l| l.id == mutation.list_id());
        let shown = list.and_then(|list| {
            let (list, items) = (list.clone(), core.items().to_vec());
            outcome(&mutation, &Snapshot { list, items })
        });
        match shown {
            Some((_, false)) => Err(format!("device {d} tab {t} does not show its own {mutation:?}")),
            _ => Ok(()),
        }
    }

    async fn join(&mut self, device: u8, list: u8) {
        let lists = self.server.lists().await;
        let Some(list) = pick(&lists, list) else { return };
        let Some((d, t)) = self.locate(device, 0) else { return };
        // `import_token` waits until storage has been read.
        let device = &self.devices[d];
        if device.tokens.get(&list.id).is_some_and(|t| t.len() > 1)
            || !device.tabs[t].core.is_restored()
            || !device.online
        {
            return;
        }
        let token = self.server.share(list.id).await;
        let device = &mut self.devices[d];
        device.tokens.entry(list.id).or_default().push(token);
        device.had.insert(list.id);
        device.reconnect_all();
        device.feed(t, |c| c.forget_cursor(list.id));
        device.start_round(t, Scope::AllKnownLists);
    }

    fn disconnect(&mut self, d: usize, t: usize, lost: u8) {
        let tab = &mut self.devices[d].tabs[t];
        if tab.socket.is_none() {
            return;
        }
        for _ in 0..lost {
            tab.outbox.pop_front();
        }
        self.devices[d].close_socket(t);
    }

    /// Move what the server announced into the connection's messages.
    fn receive(&mut self, d: usize, t: usize) {
        for (seq, mutation) in self.devices.iter_mut().flat_map(|d| d.unannounced.drain(..)) {
            self.server.announce(seq, mutation);
        }
        let Some(s) = &mut self.devices[d].tabs[t].socket else {
            return;
        };
        while let Some(applied) = s.feed.as_mut().and_then(|f| f.try_recv().ok()) {
            if s.tokens.contains_key(&applied.list_id) {
                s.incoming.push_back(Frame::Mutated(applied.seq, applied.mutation));
            }
        }
    }

    /// Returns whether anything happened.
    async fn event(&mut self, d: usize, t: usize, what: Wait) -> bool {
        self.receive(d, t);
        let device = &mut self.devices[d];
        let online = device.online;
        let who = format!("device {d} tab {t}");
        match what {
            Wait::Load => {
                let Some(cursors) = device.tabs[t].loading.take() else {
                    return false;
                };
                let stored = device.load(&cursors);
                self.trace.push(format!("    {who} loads {stored:?}"));
                device.feed(t, |c| c.restore(stored));
                device.start_round(t, Scope::AllKnownLists);
            }
            Wait::Disk => {
                let Some(write) = device.tabs[t].writes.pop_front() else {
                    return false;
                };
                self.trace.push(format!("    {who} writes {write:?}"));
                device.disk.write(write);
            }
            Wait::Timer => {
                let tab = &device.tabs[t];
                let scope = match tab.socket {
                    Some(_) => Scope::PendingOnly,
                    None => Scope::AllKnownLists,
                };
                let idle = tab.round.is_none();
                device.start_round(t, scope);
                return idle && device.tabs[t].round.is_some();
            }
            Wait::Connect => {
                let tab = &mut device.tabs[t];
                if !online || tab.socket.is_some() || !tab.core.is_restored() {
                    return false;
                }
                tab.socket = Some(Socket {
                    tokens: device.tokens.clone(),
                    feed: None,
                    incoming: Default::default(),
                    subscribed: BTreeSet::new(),
                    unannounced: None,
                });
                self.trace.push(format!("    {who} connects"));
            }
            Wait::ServerReads => {
                let tab = &mut device.tabs[t];
                let Some(s) = &mut tab.socket else { return false };
                if s.feed.is_none() {
                    // EXCLUDED: the handler subscribes just after it sends the acknowledgement, so a
                    // change in between is missed. That is for the server to fix.
                    s.feed = Some(self.server.subscribe());
                    let mut lists = BTreeSet::new();
                    for list in s.tokens.keys() {
                        if self.server.snapshot(*list).await.is_some() {
                            lists.insert(*list);
                        }
                    }
                    s.tokens.retain(|list, _| lists.contains(list));
                    s.incoming.push_back(Frame::AuthAck(lists));
                } else if let Some((seq, mutation)) = s.unannounced.take() {
                    self.trace.push(format!("    the server announces #{seq} {mutation:?}"));
                    self.server.announce(seq, mutation);
                } else if let Some(mutation) = tab.outbox.pop_front() {
                    let seq = self
                        .server
                        .apply(&mutation, s.tokens.get(&mutation.list_id()).map_or(&[], Vec::as_slice))
                        .await;
                    self.trace
                        .push(format!("    the server reads {mutation:?} from {who}: {seq:?}"));
                    s.unannounced = seq.map(|seq| (seq, mutation));
                } else {
                    return false;
                }
            }
            Wait::Frame => {
                let tab = &mut device.tabs[t];
                let Some(s) = &mut tab.socket else { return false };
                let Some(frame) = s.incoming.pop_front() else {
                    return false;
                };
                self.trace.push(format!("    {who} receives {frame:?}"));
                match frame {
                    Frame::AuthAck(lists) => {
                        s.subscribed = lists;
                        device.start_round(t, Scope::AllKnownLists);
                    }
                    Frame::ResyncRequired => device.start_round(t, Scope::AllKnownLists),
                    Frame::Mutated(seq, m) => {
                        tab.told_deleted.extend(deleted_item(&m));
                        device.feed(t, |c| c.announced(&m, seq));
                    }
                }
            }
            Wait::Request => {
                let flight = device.tabs[t].round.as_mut().and_then(|r| r.flight.as_mut());
                match flight {
                    Some(_) if !online => device.finish_request(t, true),
                    Some(Flight::Register { list, answer }) if answer.is_none() => {
                        let result = self.server.register(list, &claim(list.id)).await;
                        self.trace
                            .push(format!("    the server registers {} for {who}: {result:?}", list.id));
                        *answer = Some(result);
                    }
                    Some(Flight::Sync { token, request, answer }) if answer.is_none() => {
                        let result = self.server.sync(token, request.mutations.clone(), request.since).await;
                        self.trace
                            .push(format!("    the server answers {who}'s {request:?}: {result:?}"));
                        *answer = Some(result);
                    }
                    _ => return false,
                }
            }
            Wait::Answer => {
                let flight = device.tabs[t].round.as_ref().and_then(|r| r.flight.as_ref());
                let answered = match flight {
                    Some(Flight::Register { answer, .. }) => answer.is_some(),
                    Some(Flight::Sync { answer, .. }) => answer.is_some(),
                    None => false,
                };
                if !answered {
                    return false;
                }
                self.trace.push(format!("    {who} gets its answer"));
                device.finish_request(t, false);
            }
        }
        true
    }

    async fn catch_up(&mut self, d: usize, t: usize) -> Result<bool, String> {
        let mut any = false;
        for _ in 0..200 {
            let mut busy = false;
            for what in EVERYTHING {
                while self.event(d, t, what).await {
                    busy = true;
                    self.check_tabs(d)?;
                    if what == Wait::Timer || !self.devices[d].online {
                        break;
                    }
                }
            }
            any |= busy;
            if !busy || !self.devices[d].online || self.server.in_trouble() {
                return Ok(any);
            }
        }
        Err(format!("device {d} tab {t} never goes quiet"))
    }

    async fn settle(&mut self) -> Result<(), String> {
        self.server.set_trouble(None).await;
        for d in &mut self.devices {
            d.online = true;
            if d.tabs.is_empty() {
                let tab = d.open_tab();
                d.tabs.push(tab);
            }
        }
        for _ in 0..50 {
            let mut busy = false;
            for d in 0..self.devices.len() {
                for t in 0..self.devices[d].tabs.len() {
                    busy |= self.catch_up(d, t).await?;
                }
            }
            if busy {
                continue;
            }
            // Open tabs do not see what a closed one left unsent; the next one to open sends it.
            let Some(d) = self.devices.iter_mut().find(|d| {
                let unsent = |t: &Tab| t.core.queue().is_empty();
                !d.load(&BTreeMap::new()).queue.is_empty() && d.tabs.iter().all(unsent)
            }) else {
                return Ok(());
            };
            let tab = d.open_tab();
            d.tabs[0] = tab;
        }
        Err("the devices never go quiet".into())
    }

    /// Everything up to a list's cursor must already show, in memory and in storage: repeating it
    /// changes nothing. And an item the server called deleted must not show, not even for a moment.
    fn check_tabs(&self, d: usize) -> Result<(), String> {
        let device = &self.devices[d];
        for (t, tab) in device.tabs.iter().enumerate() {
            let told = |i: &&Item| tab.told_deleted.contains(&(i.list_id, i.id));
            if let Some(item) = tab.core.items().iter().find(told) {
                return Err(format!("device {d} tab {t}: a deleted item is back: {item:?}"));
            }
            let deleting = |id: Uuid, list_id: Uuid| {
                tab.core.queue().iter().any(|m| match m {
                    Mutation::ItemDelete { id: item, .. } => *item == id,
                    Mutation::ListDelete(list) => *list == list_id,
                    _ => false,
                })
            };
            let back = |i: &&Item| deleting(i.id, i.list_id);
            if let Some(item) = tab.core.items().iter().find(back) {
                return Err(format!("device {d} tab {t}: shows an item it is deleting: {item:?}"));
            }
            if let Some(list) = tab.core.lists().iter().find(|l| deleting(l.id, l.id)) {
                return Err(format!("device {d} tab {t}: shows a list it is deleting: {list:?}"));
            }
            for (id, cursor) in tab.core.cursors() {
                self.check_seen(d, *id, *cursor, &tab.core)
                    .map_err(|e| format!("device {d} tab {t}: {e}"))?;
            }
        }
        let fresh = device.stored_state();
        for (id, cursor) in fresh.cursors() {
            self.check_seen(d, *id, *cursor, &fresh)
                .map_err(|e| format!("device {d} storage: {e}"))?;
        }
        Ok(())
    }

    fn check_seen(&self, d: usize, id: Uuid, cursor: i64, core: &SyncCore) -> Result<(), String> {
        let (lists, items) = (core.lists(), core.items());
        let Some(history) = self.server.history.get(&id) else {
            return Ok(());
        };
        // Rows can be newer than the cursor, so a deletion after it may show already.
        let deleted_here = &self.devices[d].deleted_here;
        let deleted: BTreeSet<Uuid> = history
            .values()
            .filter(|m| matches!(m, Mutation::ItemDelete { .. } | Mutation::ListDelete(_)))
            .map(Mutation::target_id)
            .chain(deleted_here.iter().copied())
            .collect();
        if deleted.contains(&id) {
            return Ok(());
        }
        for (seq, m) in history.range(..=cursor) {
            if deleted.contains(&m.target_id()) && !matches!(m, Mutation::ItemDelete { .. }) {
                continue;
            }
            // A change that arrived before its item's add did nothing then.
            let added = history
                .iter()
                .find(|(_, a)| matches!(a, Mutation::ItemAdd(i) if i.id == m.target_id()));
            if m.target_id() != id && added.is_none_or(|(at, _)| at > seq) {
                continue;
            }
            // Sent again, an add of a deleted item is answered with the deletion.
            let resent = |q: &Mutation| matches!(q, Mutation::ItemAdd(i) if i.id == m.target_id());
            if deleted.contains(&m.target_id()) && core.queue().iter().any(resent) {
                continue;
            }
            let (mut l, mut i) = (lists.to_vec(), items.to_vec());
            m.apply_to_lists(&mut l);
            m.apply_to_items(&mut i);
            if l != lists || i != items {
                return Err(format!(
                    "the cursor of {id} is {cursor}, but this was never seen: {m:?}"
                ));
            }
        }
        Ok(())
    }

    async fn check_agreement(&self) -> Result<(), String> {
        for (d, device) in self.devices.iter().enumerate() {
            for id in device.had.iter().filter(|id| !device.tokens.contains_key(id)) {
                if self.server.snapshot(*id).await.is_some() {
                    return Err(format!("device {d} dropped {id}, which still exists"));
                }
            }
            let mut lists = Vec::new();
            let mut items: BTreeMap<Uuid, Vec<Item>> = BTreeMap::new();
            for id in device.tokens.keys() {
                let Some((snapshot, _)) = self.server.snapshot(*id).await else {
                    return Err(format!("device {d} still has a token for the deleted list {id}"));
                };
                lists.push(snapshot.list);
                let mut in_order = snapshot.items;
                in_order.sort_by_key(|i| (i.position.clone(), i.id));
                items.insert(*id, in_order);
            }
            lists.sort_by_key(|l| (l.position.clone(), l.id));
            for (t, tab) in device.tabs.iter().enumerate() {
                let who = format!("device {d} tab {t}");
                same(
                    &format!("{who} and the server: lists"),
                    &tab.core.lists().to_vec(),
                    &lists,
                )?;
                for (id, theirs) in &items {
                    let ours: Vec<Item> = tab.core.items().iter().filter(|i| i.list_id == *id).cloned().collect();
                    same(&format!("{who} and the server: items of {id}"), &ours, theirs)?;
                }
                same(
                    &format!("{who}: items of no list"),
                    &tab.core.items().len(),
                    &items.values().map(Vec::len).sum(),
                )?;
                same(&format!("{who}: queue"), &tab.core.queue(), &&[][..])?;

                let stored = device.stored_state();
                same(&format!("{who} and storage: lists"), &tab.core.lists(), &stored.lists())?;
                same(&format!("{who} and storage: items"), &tab.core.items(), &stored.items())?;
            }
            same(&format!("device {d}: stored queue"), &device.disk.queue, &vec![])?;
            same(&format!("device {d}: queue journal"), &device.disk.journal, &vec![])?;
        }
        Ok(())
    }

    /// An edit may only lose to a later write of the same field or to a deletion.
    async fn check_nothing_was_lost(&self) -> Result<(), String> {
        let deleted: BTreeSet<Uuid> = self
            .accepted
            .iter()
            .filter(|m| matches!(m, Mutation::ItemDelete { .. } | Mutation::ListDelete(_)))
            .map(Mutation::target_id)
            .collect();
        for m in &self.accepted {
            let snapshot = self.server.snapshot(m.list_id()).await.map(|(s, _)| s);
            let gone = deleted.contains(&m.list_id()) || deleted.contains(&m.target_id());
            let there = snapshot.as_ref().and_then(|s| outcome(m, s));
            match there {
                None if gone => {}
                None => return Err(format!("lost without a deletion: {m:?}")),
                Some(_) if gone => return Err(format!("deleted, but still there: {m:?}")),
                Some((at, holds)) => {
                    let edited = m.updated_at().unwrap_or(0);
                    if at < edited || (at == edited && !holds) {
                        return Err(format!("lost to an older write: {m:?}"));
                    }
                }
            }
        }
        self.check_names().await
    }

    /// Without one a tab does not notice that it missed a change.
    fn check_every_list_has_a_cursor(&self) -> Result<(), String> {
        for (d, device) in self.devices.iter().enumerate() {
            for (t, tab) in device.tabs.iter().enumerate() {
                let without = |l: &&List| device.tokens.contains_key(&l.id) && !tab.core.cursors().contains_key(&l.id);
                if let Some(list) = tab.core.lists().iter().find(without) {
                    return Err(format!("device {d} tab {t}: no cursor for list {}", list.id));
                }
            }
        }
        Ok(())
    }

    fn check_only_unacceptable_changes_failed(&self) -> Result<(), String> {
        let mut failed = self.devices.iter().flat_map(|d| &d.failed);
        match failed.find(|m| !self.unacceptable.contains(m)) {
            Some(m) => Err(format!("given up: {m:?}")),
            None => Ok(()),
        }
    }

    /// A list shows the latest of the names its users gave it.
    async fn check_names(&self) -> Result<(), String> {
        for list in self.server.lists().await {
            let names = self.accepted.iter().filter_map(|m| match m {
                Mutation::ListAdd(l) if l.id == list.id => Some((l.updated_at, &l.name)),
                Mutation::ListSet {
                    id,
                    field: ListField::Name(name),
                    updated_at,
                } if *id == list.id => Some((*updated_at, name)),
                _ => None,
            });
            let latest = names.max().map(|(_, name)| name);
            if latest != Some(&list.name) {
                return Err(format!("{} is named {:?}, not {latest:?}", list.id, list.name));
            }
        }
        Ok(())
    }

    fn check_repeats_change_nothing(&mut self) -> Result<(), String> {
        for d in 0..self.devices.len() {
            for t in 0..self.devices[d].tabs.len() {
                let device = &mut self.devices[d];
                let tab = &mut device.tabs[t];
                let before = (tab.core.lists().to_vec(), tab.core.items().to_vec());
                for id in device.tokens.keys() {
                    let history = &self.server.history[id];
                    let (request, _) = tab.core.request(*id, false);
                    let again = SyncResponse {
                        mutations: history.values().cloned().collect(),
                        cursor: *history.keys().last().unwrap(),
                        snapshot: None,
                        reset: false,
                        protocol: shared::PROTOCOL_VERSION,
                    };
                    let _ = tab.core.answered(request, Ok(again), false);
                }
                let after = (tab.core.lists().to_vec(), tab.core.items().to_vec());
                same(&format!("device {d} tab {t} before and after repeats"), &before, &after)?;
            }
        }
        Ok(())
    }
}

fn same<T: PartialEq + std::fmt::Debug>(what: &str, a: &T, b: &T) -> Result<(), String> {
    if a == b {
        Ok(())
    } else {
        Err(format!("{what} differ:\n  {a:?}\n  {b:?}"))
    }
}

/// When what `mutation` changes was last written, and whether it holds that very value.
fn outcome(mutation: &Mutation, now: &Snapshot) -> Option<(i64, bool)> {
    let list = &now.list;
    let find = |id: &Uuid| now.items.iter().find(|i| i.id == *id).cloned();
    match mutation {
        Mutation::ListAdd(_) => Some((list.updated_at, true)),
        Mutation::ListSet { field, .. } => Some(match field {
            ListField::Name(name) => (list.updated_at, list.name == *name),
            ListField::Position(position) => (list.updated_at, list.position == *position),
        }),
        Mutation::ItemAdd(item) => find(&item.id).map(|i| (i.updated_at, true)),
        Mutation::ItemSet { id, field, .. } => find(id)?
            .into_fields()
            .into_iter()
            .find(|(value, _)| std::mem::discriminant(value) == std::mem::discriminant(field))
            .map(|(value, at)| (at, value == *field)),
        Mutation::ItemDelete { .. } | Mutation::ListDelete(_) => None,
    }
}
