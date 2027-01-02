//! §7: who calls whom. We carry letters ourselves or hand them over when the other side comes to us for them; if we did not
//! find each other, we put them into the mailbox, and without one we wait and try again.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::{OptionFuture, join_all};
use futures_util::stream::{FuturesUnordered, StreamExt};
use msgr_net::crypto::{Key, random};
use msgr_net::link::{self, Failure};
use msgr_net::net::{Onion, State, Whose};
use msgr_net::pass::{OWNER, errand_key, hint, ticket};
use msgr_net::store::{ChunkId, Hint, RecordId, Request, Response, Ticket, record_id};
use tokio::task::JoinSet;
use zeroize::Zeroizing;

use crate::client::{Client, Event, Live, Result, now_ms};
use crate::db::DbError;
use crate::envelope::Queue;
use crate::model::{self as m, Contact, MailTo, Mailbox, Payload};
use crate::outbox::At;
use crate::places::{Book, Route, chunk_id, mailbox_chunk_id};
use crate::{attachments, inbox, outbox, places};

/// Our waiting polls end together, at multiples of so many seconds of the common clock: the radio of a phone wakes once
/// for all of them, and their phase tells nobody who talks with whom.
const PERIOD: u64 = 240;
/// Everybody at the very same second would be a needless crowd.
const SPREAD: u64 = 3;
/// A shorter wait is not worth a question of its own.
const SHORT: u64 = 10;
/// Between two polls the other side is still with us.
const GAP: Duration = Duration::from_secs(10);
pub(crate) const MAX_PAUSE: Duration = Duration::from_secs(1800);
/// Letters to a contact in flight at once, as many as pieces of a file: a trip there and back takes up to two seconds.
const WORKERS: usize = 12;
/// The other side is with us but there are more letters: we carry them too, it is faster.
const MANY: usize = 3;
/// `deliver` frees a letter in flight itself: through people nearby it can take a quarter of an hour.
const FLIGHT: Duration = Duration::from_secs(3600);
/// Their poll is over by then, and its end wakes us. Each contact who is online costs two such looks.
const LOOK: Duration = Duration::from_secs(PERIOD + SHORT + SPREAD);
pub(crate) const REFUSED: Duration = Duration::from_secs(600);
/// We do not wait longer than this for the person themselves if there is a mailbox: they may close the program right after
/// writing.
const PATIENCE: Duration = Duration::from_secs(20);

/// The connection with one contact. Lives in memory.
#[derive(Default)]
pub(crate) struct Peer {
    /// How many of their polls our service holds and when the last one ended.
    polls: usize,
    seen: Option<Instant>,
    /// Last time they came to wait for letters, not to peek for a moment: so they will be back.
    stays: bool,
    /// Our poll is at them now.
    calling: bool,
    fails: u32,
    /// This many times in a row they answered that they do not know us.
    pub(crate) refused: u32,
    /// Our last letter was refused or lies with us: they may have come back from an old copy and wait where we no
    /// longer look.
    unknown: bool,
    tried: Option<Instant>,
    /// They are back, and what waits for them has not been told: nothing says yet that they can read our letters.
    late: bool,
    /// We do not call earlier.
    pub(crate) next: Option<Instant>,
    /// The last thing taken for them was urgent: a confirmation or a change of address.
    pub urgent: bool,
    /// What the screen was last told: whether this contact is online.
    shown: bool,
}

impl Peer {
    pub fn came(&mut self, stays: bool) {
        self.polls += 1;
        self.stays = stays;
        self.refused = 0;
    }

    pub fn left(&mut self) {
        self.polls = self.polls.saturating_sub(1);
        self.seen = Some(Instant::now());
    }

    /// They come to us for letters themselves. If we are at them too, they may have yielded and not come back.
    pub fn visiting(&self) -> bool {
        !self.expected().is_zero()
    }

    /// This much longer we wait for them before checking again or going to them.
    fn expected(&self) -> Duration {
        match self.seen {
            _ if self.polls > 0 => LOOK,
            Some(at) if !self.calling => GAP.saturating_sub(at.elapsed()).min(LOOK),
            _ => Duration::ZERO,
        }
    }

    /// They answered us a moment ago: our next poll is on its way, and opening it takes a round trip.
    fn fresh(&self) -> Duration {
        match self.tried {
            Some(at) if self.fails == 0 => GAP.saturating_sub(at.elapsed()),
            _ => Duration::ZERO,
        }
    }

    /// How long the mark on the screen is still right if nothing happens.
    fn fades(&self) -> Duration {
        let left = self.expected().max(self.fresh());
        if left.is_zero() { MAX_PAUSE } else { left }
    }

    pub fn online(&self) -> bool {
        self.calling || self.visiting() || !self.fresh().is_zero()
    }

    /// Our last visit succeeded.
    pub fn answered(&self) -> bool {
        self.fails == 0 && self.tried.is_some()
    }

    pub fn pause(&self) -> Duration {
        self.next.map_or(Duration::ZERO, |at| at.saturating_duration_since(Instant::now()))
    }
}

/// From a half to one and a half of this time: an even step would give away that a program is calling.
fn jitter(mean: Duration) -> Duration {
    let raw = random::<2>().map_or(u16::MAX / 2, u16::from_be_bytes);
    mean.mul_f64(0.5 + f64::from(raw) / f64::from(u16::MAX))
}

/// So many times in a row a mailbox may answer with the name of its start instead of a letter.
const NAMES: u32 = 3;

/// Seconds from `now` to the next common moment, with a little spread.
fn common(now: u64) -> u64 {
    PERIOD - now % PERIOD + random::<1>().map_or(0, |[r]| u64::from(r) % (SPREAD + 1))
}

/// How long the other side holds our poll if there is nothing for us.
fn wait() -> u16 {
    stay(now_ms() / 1000)
}

/// The spread has no say in which moment is meant: it is asked twice, and the first answer tells an early reply from one in
/// time.
fn stay(now: u64) -> u16 {
    let next = if PERIOD - now % PERIOD < SHORT { PERIOD } else { 0 };
    (common(now) + next) as u16
}

/// When to come again after about `pause`. A long one ends at a common moment: the radio is awake then anyway.
fn again(pause: Duration) -> Instant {
    let mut pause = jitter(pause);
    if pause.as_secs() >= PERIOD {
        pause += Duration::from_secs(common(now_ms() / 1000 + pause.as_secs()));
    }
    Instant::now() + pause
}

/// Where a request goes and what to seal it with if a stranger carries it.
#[derive(Clone)]
pub(crate) struct To {
    pub at: Onion,
    pub key: Key,
    pub hint: Hint,
    pub ticket: Zeroizing<Ticket>,
    whose: Whose,
}

/// Streams to our own mailbox. Contact numbers start at one.
const OWN: Whose = Some(0);

impl To {
    /// The other side's service; `queue` is the one into which we write to them.
    pub fn person(contact: u32, at: Onion, queue: &Queue) -> Result<Self> {
        let (key, hint) = queue.errand(&at)?;
        Ok(Self { at, key, hint, ticket: Zeroizing::new([0; 48]), whose: Some(contact) })
    }

    pub fn mailbox(contact: u32, to: &MailTo) -> Result<Self> {
        // No pass is like that, and by it we tell a mailbox from a person.
        if *to.ticket == [0; 48] {
            return Err(crate::client::ClientError::BadInput);
        }
        let (key, hint) = (errand_key(&to.ticket)?, hint(&to.ticket));
        Ok(Self { at: to.at, key, hint, ticket: to.ticket.clone(), whose: Some(contact) })
    }

    /// Our own mailbox: in it letters wait for those who come for them themselves.
    pub fn own(mailbox: &Mailbox) -> Result<Self> {
        let ticket = Zeroizing::new(ticket(&mailbox.pass, OWNER)?);
        Ok(Self { whose: OWN, ..Self::mailbox(0, &MailTo { at: mailbox.at, ticket })? })
    }

    /// The same mailbox by a way of its own: it must not see who of its writers has come for a story.
    pub(crate) fn apart(&self) -> Self {
        Self { whose: self.whose.map(|id| id | 1 << 31), ..self.clone() }
    }

    /// By a way that nothing else has used or will use.
    pub(crate) fn once(self) -> Self {
        Self { whose: None, ..self }
    }

    pub(crate) fn is_apart(&self) -> bool {
        self.whose.is_some_and(|id| id & 1 << 31 != 0) && !self.is_ours()
    }

    /// Our own mailbox.
    pub(crate) fn is_ours(&self) -> bool {
        self.whose == OWN
    }

    pub(crate) fn is_mailbox(&self) -> bool {
        *self.ticket != [0; 48]
    }

    /// The name of a file there. In a mailbox it goes with the pass: whatever lies there from before a new one cannot be
    /// added to.
    pub(crate) fn chunk_id(&self, key: &Key) -> Result<ChunkId> {
        if self.is_mailbox() {
            mailbox_chunk_id(key, &self.at, &self.ticket)
        } else {
            chunk_id(key, &self.at)
        }
    }
}

impl Client {
    /// We have no internet of our own, but there may be people nearby who do.
    pub(crate) fn alone(&self) -> bool {
        self.errands.on() && self.live().cut
    }

    pub(crate) fn connected(&self) -> bool {
        *self.net.state().borrow() == State::Ready
    }

    /// Without our own connection nobody is online for us, whatever we knew a minute ago.
    pub(crate) fn is_online(&self, live: &Live, contact: u32) -> bool {
        self.connected() && live.peers.get(&contact).is_some_and(Peer::online)
    }

    /// Puts the mark on the screen right and says for how long it is.
    fn show_online(&self, contact: u32) -> Duration {
        let mut live = self.live();
        // Before the mark itself: what ends between the two is looked at again at once.
        let fades = live.peer(contact).fades();
        let now = self.is_online(&live, contact);
        let news = std::mem::replace(&mut live.peer(contact).shown, now) != now;
        drop(live);
        if news {
            self.emit(Event::Contacts);
        }
        fades
    }

    /// The contact responded or came themselves. Only the steps of a handshake hurry to them: whoever is back from a copy
    /// cannot read our letters, and sent anew at every answer of theirs, these would fill a mailbox.
    pub(crate) fn reached(&self, contact: u32) {
        self.answers(contact, false);
    }

    /// They have just used a queue of our letters or a session: what waits for them goes soon.
    pub(crate) fn known(&self, contact: u32) {
        self.answers(contact, true);
    }

    fn answers(&self, contact: u32, knows: bool) {
        let (news, tells) = {
            let mut live = self.live();
            let peer = live.peer(contact);
            let news = peer.fails > 0 || peer.tried.is_none();
            if knows {
                peer.refused = 0;
            } else if news {
                // The next call is a short question: a long one would tell only after minutes whether they know us.
                peer.refused = peer.refused.max(1);
            }
            (peer.fails, peer.next, peer.tried) = (0, None, Some(Instant::now()));
            peer.unknown &= !knows;
            peer.late |= news;
            let tells = knows && std::mem::take(&mut peer.late);
            if news {
                // Attachments from them no longer wait for their time.
                live.arrived.insert(contact);
            }
            if news || tells {
                outbox::together(&mut live, contact, tells);
            }
            (news, tells)
        };
        if news {
            self.emit(Event::Contacts);
        }
        if news || tells {
            self.wake.notify_waiters();
        }
    }

    /// A piece of a file came straight from them: one that failed beside it says nothing any more. The pause until our next
    /// visit stays, a channel has reasons for it.
    pub(crate) fn gave(&self, contact: u32) {
        let mut live = self.live();
        let peer = live.peer(contact);
        if !peer.answered() {
            drop(live);
            return self.reached(contact);
        }
        let news = !peer.online();
        peer.tried = Some(Instant::now());
        drop(live);
        if news {
            self.wake.notify_waiters();
        }
    }

    /// We will come again ourselves in about `times` ordinary pauses.
    pub(crate) fn come_back(&self, id: u32, times: u32) {
        self.live().peer(id).next = Some(again(self.options.pause * times));
    }

    /// What [`missed`](Self::missed) has to know of a call that begins now: whether it goes by way of people nearby.
    pub(crate) fn sets_out(&self) -> (bool, Instant) {
        (self.alone(), Instant::now())
    }

    /// `at` is the service that did not answer, `call` is how and when the call was made.
    pub(crate) fn missed(&self, contact: u32, at: Option<Onion>, call: (bool, Instant)) {
        let (alone, began) = call;
        // Our own network went or came back meanwhile: that says nothing about them.
        if !self.connected() && !self.alone() || alone != self.alone() {
            return;
        }
        if at.is_some_and(|at| self.former(contact, at)) {
            return;
        }
        let mut live = self.live();
        let peer = live.peer(contact);
        // Since this call began they have come themselves, or another one has failed too: calls that went side by side are one
        // failure, however long each of them has waited.
        let old = peer.tried.is_some_and(|at| began < at);
        if old || peer.fails > 0 && !peer.pause().is_zero() {
            return;
        }
        // This refusal has been counted already, this failure has not.
        let fails = peer.fails.max(peer.refused.saturating_sub(1));
        let pause = self.options.pause.saturating_mul(1 << fails.min(16)).min(MAX_PAUSE);
        let before = peer.answered();
        peer.fails += 1;
        // Even if a longer one is running: a file of a channel would wait for the next visit, and that may be half an hour.
        (peer.tried, peer.next) = (Some(Instant::now()), Some(again(pause)));
        let gone = before && !peer.answered();
        drop(live);
        if gone {
            self.emit(Event::Contacts);
        }
    }

    /// They have named another address while this one was being called: what it says is not about them.
    pub(crate) fn former(&self, contact: u32, at: Onion) -> bool {
        let now = self.book().ok().and_then(|b| b.routes.get(&contact)?.place.service);
        now.is_some_and(|now| at != now)
    }

    /// They have named another address: we call there at once.
    pub(crate) fn anew(&self, contact: u32) {
        let mut live = self.live();
        let peer = live.peer(contact);
        (peer.fails, peer.refused, peer.next) = (peer.fails.min(1), 0, None);
        // What we look for from them may be found there.
        live.arrived.insert(contact);
        // The letters refused there wait for nothing now.
        let ours = live.outbox.values_mut().filter(|i| i.contact == contact && !i.calling);
        ours.for_each(|i| i.busy = None);
    }

    /// How long we leave alone a mailbox that did not answer.
    pub(crate) fn rests(&self, to: &To) -> Duration {
        let live = self.live();
        let silent = if to.is_apart() { &live.mail_apart } else { &live.mail };
        let next = silent.get(&to.at).map(|(_, next)| *next);
        next.map_or(Duration::ZERO, |at| at.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn heard(&self, to: &To, answered: bool) {
        let mut live = self.live();
        // The letters neither stop nor set off because of a story: that would tie its way to theirs by the time.
        let silent = if to.is_apart() { &mut live.mail_apart } else { &mut live.mail };
        if answered {
            if silent.remove(&to.at).is_some() && !to.is_apart() {
                // The letters have been waiting for this one.
                outbox::again(&mut live);
                drop(live);
                attachments::upload_again(self, false);
                self.wake.notify_waiters();
            }
            return;
        }
        let now = Instant::now();
        let (fails, next) = silent.entry(to.at).or_insert((0, now));
        // Requests that went side by side are one failure.
        if *next <= now {
            let pause = self.options.pause.saturating_mul(1 << (*fails).min(16)).min(MAX_PAUSE);
            (*fails, *next) = (*fails + 1, again(pause));
        }
    }

    /// The person writes to a contact or looks at them: we try before the time, but not back to back.
    pub(crate) fn hurry(&self, contacts: impl IntoIterator<Item = u32>) {
        contacts.into_iter().for_each(|id| self.answer(id));
        // Once for all of them, and for a channel, which calls nobody: every request ends a pause of its own.
        self.hasten();
    }

    /// The same without a person being here: the pause before the next try to enter Tor stays, it saves the battery.
    pub(crate) fn answer(&self, contact: u32) {
        let mut live = self.live();
        let peer = live.peer(contact);
        let soon = peer.tried.map_or_else(Instant::now, |at| at + self.options.pause);
        peer.next = peer.next.map(|next| next.min(soon));
        drop(live);
        self.wake.notify_waiters();
    }

    /// Through people nearby we ask less often: every poll takes minutes and occupies the shared airtime.
    fn carried_pause(&self) -> Duration {
        self.options.pause * 4
    }

    /// A request to the person themselves, when a mailbox can take its place.
    pub(crate) async fn try_person(
        &self,
        to: &To,
        request: &Request,
        opened: impl FnOnce(),
    ) -> std::result::Result<Response, Failure> {
        // Through people nearby an answer takes minutes.
        let patience = if self.alone() { FLIGHT } else { PATIENCE };
        let asked = self.request(to, request, opened);
        tokio::time::timeout(patience, asked).await.unwrap_or(Err(Failure::Unreachable))
    }

    /// One request: ourselves or through people nearby. `opened` is called when the other side answered the call.
    pub(crate) async fn request(
        &self,
        to: &To,
        request: &Request,
        opened: impl FnOnce(),
    ) -> std::result::Result<Response, Failure> {
        if self.alone() {
            // Stories are too much to ask of others, and what somebody thinks of a post is not for others to see.
            let ours = matches!(
                request,
                Request::StoryPut { .. }
                    | Request::StoryGet { .. }
                    | Request::StoryDrop { .. }
                    | Request::Mark { .. }
            );
            return if ours {
                Err(Failure::Unreachable)
            } else {
                self.errands.ask(to, request, &|| self.alone()).await
            };
        }
        let mut state = self.net.state();
        if *state.borrow_and_update() != State::Ready {
            return Err(Failure::Unreachable);
        }
        let asked = self.ask(to, request, opened);
        let answer = tokio::select! {
            biased;
            // The streams died with the network, but by themselves they would learn that only in minutes, and all that time the
            // letter would count as in flight.
            _ = state.changed() => return Err(Failure::Unreachable),
            answer = asked => answer,
        };
        if to.is_mailbox() {
            self.heard(to, answer.is_ok());
        }
        answer
    }

    async fn ask(
        &self,
        to: &To,
        request: &Request,
        opened: impl FnOnce(),
    ) -> std::result::Result<Response, Failure> {
        let stream = {
            // All contacts at once would call in a burst noticeable from outside. Letters have places of their own: polls of
            // those who are offline wait a minute each and would hold up the queue.
            let places = match request {
                // They answered a moment ago, so the way to them is there. Behind those who are away the next poll would
                // come too late.
                Request::Poll { .. }
                    if !to.is_mailbox()
                        && to.whose.is_some_and(|id| !self.live().peer(id).fresh().is_zero()) =>
                {
                    None
                }
                Request::Poll { .. } => Some(&self.polls),
                // Our own mailbox is single and must not wait. And files are cleared away one after another, in a short time.
                Request::Fetch { .. } | Request::ChunkDrop { .. } => None,
                Request::Put { .. }
                    if !to.is_mailbox()
                        && to.whose.is_some_and(|id| self.live().peer(id).online()) =>
                {
                    Some(&self.near)
                }
                _ => Some(&self.dials),
            };
            let _place = match places {
                Some(places) => places.acquire().await.ok(),
                None => None,
            };
            // It kept silent while others were calling it: a second wave of calls would take the time from the next source.
            let waited =
                to.is_apart() || to.is_mailbox() && !matches!(request, Request::Fetch { .. });
            if waited && !self.rests(to).is_zero() {
                return Err(Failure::Unreachable);
            }
            link::dial(&self.net, &to.at, to.whose).await?
        };
        opened();
        // The call may have taken a minute, and all waits end together.
        let mut fresh = request.clone();
        if let Request::Poll { wait: w @ 1.., .. } | Request::Fetch { wait: w @ 1.., .. } =
            &mut fresh
        {
            *w = wait();
        }
        let request = &fresh;
        let asked = Instant::now();
        let answer = link::talk(stream, request).await;
        if let (Err(_), Some(who)) = (&answer, to.whose)
            && asked.elapsed() >= link::patience(request)
        {
            self.net.forget(who, &to.at, asked);
        }
        answer
    }

    pub(crate) async fn rest(&self, woken: impl Future<Output = ()>, at_most: Duration) {
        let _ = tokio::time::timeout(at_most.max(Duration::from_millis(1)), woken).await;
    }

    /// Waits until this is so. Whatever can make it so wakes us.
    pub(crate) async fn until(&self, so: impl Fn() -> bool) {
        loop {
            let woken = self.wake.notified();
            if so() {
                return;
            }
            self.rest(woken, MAX_PAUSE).await;
        }
    }
}

pub(crate) async fn run(client: &Arc<Client>) {
    tokio::join!(
        watch(client),
        notes(client),
        keep_entries(client),
        async {
            // The present one and the former ones.
            join_all((0..=places::MAX_FORMER).map(|n| fetch(client, n))).await;
        },
        visit_all(client)
    );
}

/// Entry relays survive a restart. If they were not written, the set from the seed is almost the same.
async fn keep_entries(client: &Client) {
    let Some(mut entries) = client.net.entries() else { return };
    while entries.changed().await.is_ok() {
        let now = entries.borrow_and_update().clone();
        let _ = client.db.write::<_, DbError>(|t| t.put(m::ENTRIES, &now));
    }
}

/// The connection log on the screen grows even if the state itself is the same.
async fn notes(client: &Client) {
    let mut journal = client.net.journal();
    while journal.changed().await.is_ok() {
        client.emit(Event::Status);
    }
}

/// Watches the network: when it appears we try everyone again, but not all at once.
async fn watch(client: &Client) {
    let mut state = client.net.state();
    loop {
        let now = *state.borrow_and_update();
        {
            let mut live = client.live();
            live.cut = match now {
                State::Ready => false,
                State::Blocked | State::Offline => true,
                _ => live.cut,
            };
            if now == State::Ready {
                let live = &mut *live;
                live.mail.clear();
                live.mail_apart.clear();
                outbox::again(live);
                let writing: Vec<u32> =
                    live.outbox.values().filter(|i| i.fresh()).map(|i| i.contact).collect();
                for (id, peer) in &mut live.peers {
                    let soon = writing.contains(id) || live.active.contains(id);
                    let wait = if soon { Duration::ZERO } else { client.options.pause };
                    // We remember that we were apart: `reached` will bring the letters back from the mailbox.
                    peer.fails = 1;
                    // The network cut their poll off: whether they will come back by themselves is unknown, and they think the
                    // same.
                    peer.seen = None;
                    peer.next = Some(Instant::now() + jitter(wait));
                }
            }
        }
        if now == State::Ready {
            attachments::upload_again(client, true);
            client.errands.online();
        }
        client.emit(Event::Status);
        client.wake.notify_waiters();
        if state.changed().await.is_err() {
            return;
        }
    }
}

/// Two tasks per contact: one carries letters, the other waits for them.
async fn visit_all(client: &Arc<Client>) {
    let mut open = HashMap::new();
    let mut tasks = JoinSet::new();
    loop {
        let woken = client.wake.notified();
        if let Ok(book) = client.book() {
            open.retain(|id, task: &mut tokio::task::AbortHandle| {
                let keep = book.routes.contains_key(id);
                if !keep {
                    task.abort();
                }
                keep
            });
            for id in book.routes.keys().copied() {
                open.entry(id).or_insert_with(|| {
                    let client = client.clone();
                    tasks.spawn(async move { tokio::join!(send(&client, id), listen(&client, id)) })
                });
            }
        }
        tokio::select! {
            () = woken => {}
            Some(_) = tasks.join_next() => {}
        }
    }
}

/// The error is how long to wait. A full disk gets room again without telling us, so when the
/// database is unreadable the wait is short.
fn route(client: &Client, id: u32) -> std::result::Result<(Arc<Book>, Route), Duration> {
    let book = client.book().map_err(|_| client.options.pause)?;
    let route = book.routes.get(&id).ok_or(MAX_PAUSE)?.clone();
    Ok((book, route))
}

/// Carries letters to a contact.
async fn send(client: &Client, id: u32) {
    let mut flights = FuturesUnordered::new();
    loop {
        let woken = client.wake.notified();
        let (due, next) = outbox::waiting(client, id);
        let (room, wait) = plan(client, id, due);
        let free = due > 0 && wait.is_zero() && flights.len() < room;
        if free && let Some(seq) = outbox::choose(client, id, FLIGHT, outbox::Taker::Call) {
            flights.push(carry(client, id, seq));
            continue;
        }
        // A stranger could have just taken the letter: its time is different now.
        let next = if free { outbox::waiting(client, id).1 } else { next };
        let wait = if wait.is_zero() { next.unwrap_or(MAX_PAUSE) } else { wait };
        tokio::select! {
            Some(()) = flights.next() => {}
            () = client.rest(woken, wait) => {}
        }
    }
}

/// How many letters may be carried at once and how much longer to wait before starting.
fn plan(client: &Client, id: u32, due: usize) -> (usize, Duration) {
    let (book, route) = match route(client, id) {
        Ok(found) => found,
        Err(wait) => return (0, wait),
    };
    if !client.connected() && !client.alone() {
        return (0, MAX_PAUSE);
    }
    let mut live = client.live();
    let peer = live.peer(id);
    if peer.visiting() && peer.stays && due <= MANY {
        return (0, peer.expected());
    }
    let room = if peer.fails == 0 && peer.tried.is_some() { WORKERS } else { 1 };
    // Perhaps a former one: a link that nobody has answered yet names it.
    let own = book.own_for(&route).is_some();
    if route.place.mailbox.is_some() || own && ours(&book, &route, peer) {
        return (room, Duration::ZERO);
    }
    match route.place.service {
        Some(_) => (room, peer.pause()),
        // They come for it themselves. If they are gone, it goes to our mailbox, and nobody else tells us about that.
        None if own => (0, peer.expected().max(peer.fresh()).max(GAP / 10)),
        None => (0, MAX_PAUSE),
    }
}

/// Our own mailbox is not for those we are in touch with: they do not look there now. But without a service on either
/// side there is no other way to be in touch.
fn ours(book: &Book, route: &Route, peer: &Peer) -> bool {
    !peer.online() || route.place.service.is_none() && !book.direct
}

/// A letter on its way. Cut short together with its task it is free again: a task that is being stopped may take one more
/// after the next run has already begun.
struct Flight<'a>(&'a Client, u64);

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        if let Some(meta) = self.0.live().outbox.get_mut(&self.1).filter(|meta| meta.calling()) {
            meta.release();
        }
    }
}

/// What is deleted on the way goes no further: neither to the next mailbox nor to people nearby.
async fn carry(client: &Client, id: u32, seq: u64) {
    tokio::select! {
        biased;
        () = client.until(|| !client.live().outbox.contains_key(&seq)) => {}
        () = deliver(client, id, seq) => {}
    }
}

async fn deliver(client: &Client, id: u32, seq: u64) {
    let _flight = Flight(client, seq);
    let Some((item, queue)) = outbox::ready(client, id, seq) else { return };
    let (Some(envelope), Ok((book, mut route))) = (item.envelope, route(client, id)) else {
        return outbox::postpone(client, seq, client.options.pause);
    };
    // The book may be a moment behind the database, and where they no longer look a letter lies for hours.
    if let Ok(Some(c)) = client.db.get::<Contact>(&m::contact(id)) {
        (route.place, route.knows) = (c.place, c.knows);
    }
    let (sent, call) = (record_id(&envelope), client.sets_out());
    let talks = AtomicBool::new(false);
    let put = async |to: &To, hasty: bool| {
        let opened = || talks.store(true, Ordering::Relaxed);
        let tok = queue.token(&to.at).ok()?;
        let request = Request::Put { ticket: *to.ticket, tok, envelope: envelope.clone() };
        Some(if hasty {
            client.try_person(to, &request, opened).await
        } else {
            client.request(to, &request, opened).await
        })
    };
    let stored = route.place.mailbox.is_some() || book.own_for(&route).is_some();
    let mut pause = Duration::from_secs(3);
    // A step answers those who were here a moment ago, though our own poll may have been refused since: they do not
    // know the new queue before the last step, and that one must not go round by a mailbox nobody reads.
    let step = matches!(item.payload, Payload::Handshake { .. });
    let direct = route.place.service.filter(|_| step || client.live().peer(id).pause().is_zero());
    if direct.is_none() && route.place.service.is_some() {
        pause = Duration::ZERO;
    }
    if let Some(to) = direct.and_then(|at| To::person(id, at, &queue).ok()) {
        let here = || client.live().peer(id).answered();
        let waits = || client.live().waits.get(&(id, false)).copied();
        let (away, before, began) = (!here(), waits(), Instant::now());
        let come = async {
            loop {
                let woken = client.wake.notified();
                // Gone without a word and back, they only begin a new wait. A call that is well ends sooner than that.
                let (rang, begun) = (began.elapsed(), waits() != before);
                let anew = begun && rang >= GAP;
                if away && here() || anew {
                    // If they have picked up, the answer is a moment away, and the letter would go twice.
                    if talks.load(Ordering::Relaxed) && !anew {
                        tokio::time::sleep(GAP / 2).await;
                    }
                    return;
                }
                let left = if begun { GAP.saturating_sub(rang) } else { MAX_PAUSE };
                client.rest(woken, left).await;
            }
        };
        let answer = tokio::select! {
            biased;
            answer = put(&to, stored) => answer,
            // They are here, and this call may ring for a minute more: they take the letter themselves, or we call anew.
            () = come, if !step && !call.0 => {
                outbox::postpone(client, seq, Duration::ZERO);
                return client.wake.notify_waiters();
            }
        };
        match answer {
            Some(Ok(Response::Empty)) => {
                // A step of a handshake does not mean that they know us already.
                client.answers(id, !step);
                if outbox::finish(client, seq, sent, At::Person).is_ok() {
                    return;
                }
                return outbox::postpone(client, seq, REFUSED);
            }
            _ if client.former(id, to.at) => pause = Duration::ZERO,
            // They do not know us any more: deleted us or lost their database.
            Some(Ok(_)) => {
                pause = REFUSED;
                if !std::mem::replace(&mut client.live().peer(id).unknown, true) {
                    // A reason to go to them, and `listen` may be asleep for half an hour.
                    client.wake.notify_waiters();
                }
            }
            // They are there but hung up: the disk may be full. We come back at an even pace,
            // growing pauses are for those who are away.
            Some(Err(Failure::Broken)) => {
                client.come_back(id, 6);
                pause = Duration::ZERO;
            }
            // The contact's pause will not let us call again, and they can take the letter itself earlier.
            _ => {
                client.missed(id, Some(to.at), call);
                pause = Duration::ZERO;
            }
        }
    }
    // `astray` — the one of ours where they look first has not taken it.
    let (mut silent, mut astray, mut mute) = (false, false, Vec::new());
    for (to, spare) in mailboxes(client, id, &book, &route, &queue, item.tries) {
        if spare && !silent {
            continue;
        }
        let (rests, began) = (client.rests(&to), Instant::now());
        let born = || client.live().born.get(&to.at).copied();
        let before = born();
        let put = if rests.is_zero() { put(&to, false).await } else { None };
        astray |= to.whose == OWN && !matches!(put, Some(Ok(Response::Empty)));
        match put {
            Some(Ok(Response::Empty)) => {
                // They have come in the meantime, and have already looked there. They may even have gone again.
                let came = || {
                    let mut live = client.live();
                    let peer = live.peer(id);
                    let been = peer.seen.is_some_and(|at| at > began);
                    to.whose == OWN && !step && (been || !ours(&book, &route, peer))
                };
                let here = came();
                if to.whose == OWN && route.place.service.is_some() && !here {
                    // It lies with us. Whoever is back from a copy may not know this mailbox, so we look for them too.
                    // And when we meet, that is news: they do not look into our mailbox while they think that we never parted.
                    let mut live = client.live();
                    let peer = live.peer(id);
                    (peer.unknown, peer.fails) = (true, peer.fails.max(1));
                    client.wake.notify_waiters();
                }
                // They may still look into another one of ours, whichever was asked first this time.
                let other = book.own_for(&route).is_some_and(|b| b.at != to.at);
                let at = match (to.whose == OWN, spare || astray || other) {
                    (false, _) => At::Theirs,
                    (true, false) => At::Ours,
                    (true, true) => At::Spare(other),
                };
                if outbox::finish(client, seq, sent, at).is_ok() {
                    // Or it has started anew since it took the letter.
                    if here || came() || before.is_some() && before != born() {
                        outbox::soon(&mut client.live(), seq);
                        client.wake.notify_waiters();
                    }
                    return;
                }
                return outbox::postpone(client, seq, REFUSED);
            }
            Some(Ok(_)) => {
                pause = REFUSED;
                // Their pass may be over, and then they look into ours.
                silent |= to.whose != OWN;
            }
            _ => {
                silent = true;
                mute.push(to);
            }
        }
    }
    // Only now: one of them may have answered somebody else meanwhile.
    if let Some(rests) = mute.iter().map(|to| client.rests(to)).min() {
        // It may be time to call them earlier than any mailbox.
        let call = client.live().peer(id).pause();
        let rests = if route.place.service.is_some() { rests.min(call) } else { rests };
        pause = pause.max(client.options.pause).max(rests);
    }
    // Our own internet is back, or our mailbox has been changed: what has failed was asked of others.
    let now = client.book();
    let moved = now.is_ok_and(|now| now.mailbox != book.mailbox || now.direct != book.direct);
    if call.0 && !client.alone() || moved {
        pause = Duration::ZERO;
    }
    // Not if they have named another place while it was on its way to this one.
    let pause = outbox::reject(client, seq, &sent, pause);
    if pause.is_zero() || client.live().peer(id).polls > 0 {
        // Their poll was asleep while the letter was in flight.
        client.wake.notify_waiters();
    }
}

/// Where a letter waits for the contact, the best place first. `true` — a spare one: they look there only while their own
/// mailbox is silent.
fn mailboxes(
    client: &Client,
    id: u32,
    book: &Book,
    route: &Route,
    queue: &Queue,
    tries: u32,
) -> Vec<(To, bool)> {
    let his = route.place.mailbox.as_ref().and_then(|b| To::mailbox(id, b).ok());
    let known = book.own_for(route);
    let now = book.mailbox.as_ref().filter(|now| known != Some(*now));
    let mut own: Vec<_> = known.into_iter().chain(now).filter_map(|b| To::own(b).ok()).collect();
    // They may look into the present one already: only their receipt was lost, together with the mailbox it lay in.
    if tries % 2 == 1 {
        own.reverse();
    }
    // Whoever is back from a copy has found our mailbox and waits for the answer there, while the one of theirs that we
    // know may be a former one.
    let answer = !book.direct && route.knock.as_ref().is_some_and(|q| q.to_inviter == *queue);
    let away = ours(book, route, client.live().peer(id));
    // They are online and only one call broke: we will give it straight to them.
    own.retain(|_| answer || away);
    // Whoever has neither a service nor a reason to look for us looks only into their own.
    let spare = !answer && his.is_some() && route.place.service.is_none();
    let his = his.filter(|_| !answer || own.is_empty());
    his.map(|to| (to, false)).into_iter().chain(own.into_iter().map(|to| (to, spare))).collect()
}

/// How often we look into the mailbox of somebody. Those known only from groups may be very many: all together they are visited
/// no more often than a group of 32 would be.
fn glances(book: &Book, route: &Route) -> Duration {
    let quiet = book.routes.values().filter(|r| r.quiet).count().div_ceil(32);
    if route.quiet { MAX_PAUSE * quiet.max(1) as u32 } else { MAX_PAUSE }
}

/// Waits for letters from a contact: keeps a poll at them until they come to us themselves.
async fn listen(client: &Client, id: u32) {
    let _asking = Asking(client, id);
    let (mut ack, mut way) = ([0; 8], 0);
    let mut held = false;
    // While we were apart, they could have left letters in their mailbox.
    let mut apart = true;
    // Broken off together with the network, a look counts for nothing.
    let cut = AtomicBool::new(false);
    let glance = async |route: Route| {
        let (alone, mut state) = (client.alone(), client.net.state());
        let ready = *state.borrow_and_update() == State::Ready;
        let found = check_mailbox(client, id, route).await;
        // It may be back already.
        let gone = !alone && (!ready || state.has_changed().unwrap_or(true));
        cut.fetch_or(gone || alone != client.alone(), Ordering::Relaxed);
        found
    };
    // It goes on beside our polls: a mailbox that does not answer must not hold up what they give us themselves.
    let mut look = None;
    let (mut look_at, mut was_deaf) = (Instant::now(), false);
    // There is a reason to visit a contact from a group, and no visit has succeeded since it appeared.
    let (mut needed, mut owed, mut unsure) = ([false; 3], false, false);
    // What we knew about it is lost with a restart. With letters waiting we ask once; the answer puts it right.
    client.live().peer(id).unknown = true;
    loop {
        let woken = client.wake.notified();
        let fades = client.show_online(id);
        let (book, route) = match route(client, id) {
            Ok(found) => found,
            Err(wait) => {
                client.rest(woken, wait).await;
                continue;
            }
        };
        let (visiting, wait) = {
            let mut live = client.live();
            let peer = live.peer(id);
            // Both call towards each other: the one whose address is greater yields.
            let first = held && book.main < route.place.service;
            // I was polling, and their poll has already ended: there is nobody to yield to, they are waiting for me.
            let yields = if held { peer.polls > 0 && !first } else { peer.visiting() };
            // Whoever has no service cannot be called: a letter of theirs says for a moment longer that they are here.
            let called = route.place.service.is_some();
            let pause = if called { peer.pause() } else { peer.pause().max(peer.fresh()) };
            (peer.visiting(), if yields { peer.expected() } else { pause })
        };
        // Without a service of our own letters come to the mailbox, and there is no point in polling everyone.
        let (deaf, lost) = {
            let mut live = client.live();
            // Letters do not come to our own mailbox now, but they can still be asked for.
            let deaf = live.mailbox == Some(false);
            // Only while there is something to give: whoever has removed us is not asked for ever.
            (deaf, live.peer(id).unknown && outbox::expects(&live, id))
        };
        let needs = [route.unproven, deaf, lost].map(|need| need && route.quiet);
        let lost = deaf || lost;
        // Begun, a handshake goes on, and what was taken is confirmed, though the reason for the visit may be gone.
        let more = ack != [0; 8];
        let begun = unsure || held && more;
        let stays = route.joining || route.unproven || lost || book.direct;
        let wanted = !route.invited && (stays || begun);
        let online = client.connected() || client.alone();
        if cut.swap(false, Ordering::Relaxed) {
            (apart, look_at) = (true, Instant::now());
        }
        // A contact only from a group: when they appear online we visit them once, and after that letters are carried as usual.
        // If a call to us fails, the letter stays in their mailbox: we look there from time to time. While our own one is
        // silent, they have nowhere to put it.
        let visited = route.quiet && (route.place.mailbox.is_some() || deaf && !book.direct);
        if deaf && !was_deaf {
            look_at = Instant::now();
        }
        was_deaf = deaf;
        // One reason may begin while another goes on.
        let anew = needs.iter().zip(needed).any(|(now, before)| *now && !before);
        owed = needs.contains(&true) && (owed || anew);
        needed = needs;
        // Not while a look is under way: no other would begin, and we would call without a pause until it ends.
        apart |= visited && look.is_none() && look_at <= Instant::now();
        // One letter was taken, more may be left.
        let rest = !apart && !owed && !unsure && !more;
        let met = route.quiet && !route.joining && !client.alone() && online && rest;
        if !wanted || !online || met || !wait.is_zero() {
            held = false;
            if (!wanted || !online) && look.take().is_some() {
                // Given up half-way, it counts for nothing.
                (apart, look_at) = (true, Instant::now());
            }
            if online && wanted && visiting && std::mem::take(&mut apart) {
                look_at = again(glances(&book, &route));
                // One that is under way goes on: left alone, it would keep its place among the calls.
                let now = look.take().unwrap_or_else(|| Box::pin(glance(route)));
                if meanwhile(client, id, now).await {
                    look_at = again(client.options.pause);
                }
                continue;
            }
            apart |= !visiting && !met;
            let wait = if wait.is_zero() { MAX_PAUSE } else { wait };
            let mut soon = MAX_PAUSE;
            // Their mailbox has a time of its own: the calls may have pauses as long as that. Before a call that is near it does
            // not go alone: when the network comes up, all of them would stand in front of the polls of friends.
            if wait > client.options.pause * 2 && online && wanted && visited && look.is_none() {
                if look_at <= Instant::now() {
                    look_at = again(glances(&book, &route));
                    look = Some(Box::pin(glance(route)));
                } else {
                    soon = look_at.saturating_duration_since(Instant::now());
                }
            }
            // A visit ends silently: come back in time to take the mark off the screen.
            tokio::select! {
                () = client.rest(woken, wait.min(fades).min(soon)) => {}
                // Not given up half-way: it would begin anew with every call.
                Some(found) = OptionFuture::from(look.as_mut()), if look.is_some() => {
                    look = None;
                    if found {
                        look_at = again(client.options.pause);
                    }
                }
            }
            continue;
        }
        // A call that fails is tried again soon, and with every try the mailboxes of a big group would be visited.
        let due = !route.quiet || route.joining || look_at <= Instant::now();
        if apart && due && look.is_none() {
            look = Some(Box::pin(glance(route.clone())));
            look_at = again(glances(&book, &route));
        }
        let (mut found, mut made) = (false, client.sets_out());
        let work = async {
            let call = call(client, id, &route, stays, &mut ack, &mut way, &mut made.1);
            tokio::pin!(call);
            loop {
                tokio::select! {
                    held = &mut call => break held,
                    Some(got) = OptionFuture::from(look.as_mut()), if look.is_some() => {
                        (found, look) = (got, None);
                    }
                }
            }
        };
        held = meanwhile(client, id, work).await;
        if !held {
            // Before the answer of the mailbox: they may come to us themselves while it is being waited for.
            client.missed(id, route.place.service, made);
        }
        // Before it too: whoever has hung up is not here, and letters to them go through a mailbox.
        let calling = std::mem::take(&mut client.live().peer(id).calling);
        if calling && !held {
            client.emit(Event::Contacts);
        }
        apart = !held;
        // Back from a copy they know us only by a handshake. They may have no way to us, so it goes on only here, and its
        // next step may not be there yet.
        unsure = held && route.quiet && client.live().peer(id).unknown;
        if unsure && ack == [0; 8] {
            client.live().peer(id).next = Some(again(client.options.pause));
        }
        owed &= !held;
        if held && !unsure {
            // Refused from now on, a letter is a new reason.
            needed[2] = false;
        }
        if !held && let Some(look) = look.take() {
            found = meanwhile(client, id, look).await;
        }
        // Where one letter lay, the next one will lie soon.
        let next = again(client.options.pause);
        if found {
            look_at = next;
        }
        if !held {
            let mut live = client.live();
            let peer = live.peer(id);
            if found && !peer.answered() {
                // A handshake goes on through the mailbox.
                (peer.fails, peer.next) = (1, Some(next));
            }
        // A letter came, there may be more: the next poll will manage to go out within the same meeting.
        } else if client.alone() && ack == [0; 8] {
            let pause = client.carried_pause() * if route.quiet { 8 } else { 1 };
            client.live().peer(id).next = Some(Instant::now() + jitter(pause));
        }
    }
}

/// A mailbox may be silent for a minute and a call may last as long, and the person may come and go in this time: the mark
/// on the screen follows them.
async fn meanwhile(client: &Client, id: u32, look: impl Future<Output = bool>) -> bool {
    tokio::pin!(look);
    loop {
        let woken = client.wake.notified();
        let fades = client.show_online(id);
        tokio::select! {
            found = &mut look => return found,
            () = client.rest(woken, fades) => {}
        }
    }
}

/// Whoever is not asked any more is not here because of our call.
struct Asking<'a>(&'a Client, u32);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        let mut live = self.0.live();
        let calling = live.peers.get_mut(&self.1).map(|peer| std::mem::take(&mut peer.calling));
        drop(live);
        if calling == Some(true) {
            self.0.emit(Event::Contacts);
        }
    }
}

/// One poll of a contact's service. `false` means they did not answer or do not know us. `made` is the last sign of theirs in
/// it: what goes wrong afterwards is a failure. Without `stays` nothing more is waited for there.
async fn call(
    client: &Client,
    id: u32,
    route: &Route,
    stays: bool,
    ack: &mut RecordId,
    way: &mut usize,
    made: &mut Instant,
) -> bool {
    let Some(at) = route.place.service else { return false };
    // A handshake is asked for again and again, so each time we stay: otherwise it would be a loop without a pause.
    let alone = client.alone();
    // At first, and after a failure or a refusal, a short question: that they pick up says nothing yet.
    let doubt = {
        let mut live = client.live();
        let peer = live.peer(id);
        peer.fails > 0 || peer.refused > 0 || peer.tried.is_none()
    };
    let short = alone || doubt || !stays || route.quiet && !route.joining;
    let wait = if short { 0 } else { wait() };
    // The queue does not change on both sides at once: which of the two the other side knows, they will tell. And if they were
    // restored from a backup, they know neither and wait in the last one.
    let ours = route.recv.iter().map(|q| (true, q, route.send.as_ref().unwrap_or(q)));
    let knock = route.knock.iter().map(|q| (false, &q.from_inviter, &q.to_inviter));
    let mut ways: Vec<_> = ours.chain(knock).collect();
    if alone {
        // Through people nearby nobody says that a queue is unknown, there is only silence: next time the next one.
        let first = *way % ways.len().max(1);
        ways.rotate_left(first);
    }
    // All of them ask to wait until the same moment.
    let asked = Instant::now();
    for (session, queue, seal) in ways {
        let to = To::person(id, at, seal);
        let (Ok(to), Ok(tok)) = (to, queue.token(&at)) else { return false };
        let opened = || {
            if doubt {
                return;
            }
            client.reached(id);
            *made = Instant::now();
            let first = !std::mem::replace(&mut client.live().peer(id).calling, true);
            if first {
                client.emit(Event::Contacts);
                // The letter may have been waiting for them to come themselves, and they yielded to us.
                client.wake.notify_waiters();
            }
        };
        match client.request(&to, &Request::Poll { tok, ack: *ack, wait }, opened).await {
            Ok(Response::Refused) => {}
            Err(_) => {
                // A call that the network cut short says nothing about the queue. Counted, it sent the first question
                // through people nearby to the wrong one, and that cost six minutes.
                *way = if alone { way.wrapping_add(1) } else { 0 };
                return false;
            }
            Ok(reply) => {
                // Not saved, so not confirmed: the letter will be given again, but not right away.
                if let Response::Record(data) = &reply
                    && inbox::receive(client, id, data).is_err()
                {
                    return false;
                }
                client.answers(id, session);
                *made = Instant::now();
                client.live().peer(id).refused = 0;
                if !session && !route.recv.is_empty() {
                    // They picked up, and no queue of our letters is known there.
                    client.live().peer(id).unknown = true;
                }
                let before = std::mem::take(ack);
                if !matches!(reply, Response::Record(_)) {
                    // The queue of a handshake may be known and stay empty for ever: letters come to the first one.
                    *way = 0;
                }
                if let Response::Record(data) = reply {
                    *ack = record_id(&data);
                }
                // The same letter again: what we have confirmed does not reach their disk.
                if *ack == before && before != [0; 8] || *ack == [0; 8] && hasty(asked, wait) {
                    client.live().peer(id).next = Some(again(client.options.pause));
                }
                return true;
            }
        }
    }
    client.live().peer(id).refused += 1;
    false
}

/// Asked to answer in `wait` seconds if there was nothing, they did it much earlier. Asked again at once, whoever does so
/// each time would keep our radio awake.
fn hasty(asked: Instant, wait: u16) -> bool {
    asked.elapsed() + Duration::from_secs(10) < Duration::from_secs(wait.into())
}

/// `true` if something was waiting for us there.
async fn check_mailbox(client: &Client, id: u32, route: Route) -> bool {
    let to = route.place.mailbox.as_ref().and_then(|b| To::mailbox(id, b).ok());
    let Some(to) = to.filter(|to| client.rests(to).is_zero()) else { return false };
    let mut found = false;
    let knock = route.knock.iter().map(|q| &q.from_inviter);
    for queue in route.recv.iter().chain(&route.late).chain(knock) {
        let Ok(tok) = queue.token(&to.at) else { return found };
        let mut ack = [0; 8];
        loop {
            let poll = Request::Poll { tok, ack, wait: 0 };
            let data = match client.request(&to, &poll, || ()).await {
                Ok(Response::Record(data)) => data,
                Ok(_) => break,
                // It is silent, and the other queues are there as well.
                Err(_) => return found,
            };
            if inbox::receive(client, id, &data).is_err() {
                return found;
            }
            let before = std::mem::replace(&mut ack, record_id(&data));
            found = true;
            // It gives the same again and again.
            if ack == before {
                break;
            }
        }
    }
    if route.place.service.is_none() {
        // That was the only place to ask, and it has answered.
        client.live().peer(id).unknown = false;
    }
    found
}

/// Takes letters from our own mailbox: `n` is 0 for the present one, then the former ones.
async fn fetch(client: &Client, n: usize) {
    let (mut ack, mut fails, mut last, mut names) = ([0; 8], 0, None, 0);
    let mailbox_of = |b: &Book| match n.checked_sub(1) {
        None => b.mailbox.clone(),
        Some(at) => b.former.get(at).map(|old| old.mailbox.clone()),
    };
    // The person is told only about the present one, and only then is it a reason to go to everybody ourselves.
    let works = |works| {
        if n == 0 {
            client.set_mailbox_works(works);
        }
    };
    loop {
        let woken = client.wake.notified();
        let book = client.book().ok();
        let rest = if book.is_some() { MAX_PAUSE } else { client.options.pause };
        let mailbox = book.as_ref().and_then(|b| mailbox_of(b));
        let blocked = book.map(|b| b.blocked.clone()).unwrap_or_default();
        if mailbox != last {
            (ack, fails, last) = ([0; 8], 0, mailbox.clone());
            works(None);
        }
        let to = mailbox.as_ref().and_then(|m| To::own(m).ok());
        let (Some(mailbox), Some(to)) = (mailbox, to) else {
            works(None);
            client.rest(woken, rest).await;
            continue;
        };
        // People nearby are asked about the present one only.
        if !client.connected() && (n > 0 || !client.alone()) {
            works(None);
            client.rest(woken, MAX_PAUSE).await;
            continue;
        }
        let alone = client.alone();
        // After a failure first a short question: whether it works again is known at once.
        let wait = if alone || fails > 0 { 0 } else { wait() };
        // Those who carry our requests bring the letters: nothing is to be learned from them about a restart.
        let born = if alone {
            [0; 8]
        } else {
            client.live().born.get(&to.at).copied().unwrap_or([255; 8])
        };
        let (pass, blocked) = (*mailbox.pass, blocked);
        let request = Request::Fetch { pass, ack, wait, born, blocked: blocked.clone() };
        let changed = async {
            // The mailbox was changed or closed for someone: we wait for neither an answer nor a pause.
            loop {
                let woken = client.wake.notified();
                let same = |b: Arc<Book>| {
                    mailbox_of(&b).as_ref() == Some(&mailbox) && b.blocked == blocked
                };
                if !client.book().is_ok_and(same) {
                    return;
                }
                woken.await;
            }
        };
        tokio::pin!(changed);
        let asked = Instant::now();
        let got = tokio::select! {
            // One that refuses us picks up as well.
            got = client.request(&to, &request, || if fails == 0 { works(Some(true)) }) => got,
            () = &mut changed => continue,
        };
        // Neighbours who carry our requests say nothing about the mailbox.
        let mute = got.is_err() && !client.alone();
        match got {
            Ok(Response::Record(data)) => {
                // Not only on the call: people nearby bring the answer without one.
                works(Some(true));
                let before = ack;
                if keep(client, &data).is_ok() {
                    (ack, names) = (record_id(&data), 0);
                    // Or it gives the same again and again.
                    if ack != before {
                        fails = 0;
                        continue;
                    }
                }
                fails += 1;
            }
            Ok(Response::Empty) => {
                works(Some(true));
                (ack, fails, names) = ([0; 8], 0, 0);
                if !client.alone() && !hasty(asked, wait) {
                    continue;
                }
            }
            // It names its start instead of a letter: we did not know it, and the next answer is a letter.
            Ok(Response::Born(now)) if !alone && now != born => {
                works(Some(true));
                fails = 0;
                client.born(to.at, now);
                names += 1;
                if names <= NAMES {
                    continue;
                }
            }
            // It was asked by a way that is no more, and what failed there says nothing about the next one.
            Err(_) if alone != client.alone() || !client.connected() && !alone => {
                fails = 0;
                continue;
            }
            // The pass will not do: it expired or the mailbox changed its key.
            Ok(Response::Refused | Response::Born(_)) => {
                works(Some(false));
                fails += 1;
            }
            Err(_) => {
                fails += 1;
                // One long wait cut short is an ordinary thing, and without the mailbox we go to every contact ourselves.
                if fails > 1 {
                    works(Some(false));
                }
            }
        }
        let pause = client.options.pause.saturating_mul(1 << fails.min(6)).min(MAX_PAUSE);
        let pause = if client.alone() { pause.max(client.carried_pause()) } else { pause };
        let mut state = client.net.state();
        let ready = *state.borrow_and_update() == State::Ready;
        let silent = || client.live().mail.contains_key(&to.at);
        let answers = async {
            loop {
                let woken = client.wake.notified();
                if !silent() {
                    return;
                }
                woken.await;
            }
        };
        tokio::select! {
            () = tokio::time::sleep(jitter(pause)) => {}
            () = changed => {}
            // It has taken a letter of ours meanwhile: there may be some for us too.
            () = answers, if mute => {}
            // The internet is back: earlier failures say nothing.
            _ = state.wait_for(|s| (*s == State::Ready) != ready) => fails = 0,
        }
    }
}

fn keep(client: &Client, envelope: &[u8]) -> Result<()> {
    if let Some(contact) = inbox::owner(client, envelope)? {
        inbox::receive(client, contact, envelope)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use msgr_net::net::{Net, onion};

    use super::*;
    use crate::db::Tx;
    use crate::model::{Contact, Mailbox, Outgoing, Settings};
    use crate::testkit::{change, friends, setup, texts};

    #[tokio::test]
    async fn a_letter_cut_short_on_its_way_is_free_again() {
        let (_dir, a, _b) = friends("cut-short");
        a.send_text(1, "привет").unwrap();
        let due = || outbox::waiting(&a, 1).0;
        let before = due();
        let seq = outbox::choose(&a, 1, FLIGHT, outbox::Taker::Call).unwrap();
        assert_eq!(due(), before - 1);
        drop(Flight(&a, seq));
        assert_eq!(due(), before);
    }

    /// Circuits are kept apart by the owner of the call: the mailbox must not see that a writer of its is watching.
    #[test]
    fn a_story_is_fetched_by_a_way_of_its_own() {
        let ticket = Zeroizing::new([1; 48]);
        let to = To::mailbox(1, &MailTo { at: [5; 32], ticket }).unwrap();
        let apart = to.apart();
        assert!(apart.whose != to.whose && !apart.is_ours() && apart.is_mailbox());
        assert!(apart.is_apart() && !to.is_apart() && !To { whose: OWN, ..to.clone() }.is_apart());
        assert_eq!((apart.at, apart.apart().whose), (to.at, apart.whose));
    }

    #[test]
    fn polls_end_together() {
        for now in [0, 1, 100, 239, 240, 1_800_000_123] {
            let end = now + common(now);
            assert!(end > now && end % PERIOD <= SPREAD, "{now}");
        }
        assert!((SHORT..PERIOD + SHORT + SPREAD).contains(&wait().into()));
        // Nobody goes to them while the longest of these questions may still be open.
        let asked = Peer { polls: 1, ..Peer::default() };
        assert!(asked.expected() >= Duration::from_secs(PERIOD + SHORT - 1 + SPREAD));
        let long = again(MAX_PAUSE).duration_since(Instant::now()).as_secs();
        assert!((now_ms() / 1000 + long + 1) % PERIOD <= SPREAD + 2, "with those who are here");
        let short = again(Duration::from_secs(10)).duration_since(Instant::now());
        assert!(short <= Duration::from_secs(15));
    }

    /// A contact is online only if the last call to them succeeded and was not long ago.
    #[test]
    fn a_contact_who_has_just_answered_is_online() {
        let ago = |past: Duration, fails| {
            let tried = Some(Instant::now().checked_sub(past).unwrap());
            Peer { tried, fails, ..Peer::default() }.online()
        };
        assert!(ago(GAP / 2, 0));
        assert!(!ago(GAP * 2, 0), "silent for too long");
        assert!(!ago(Duration::ZERO, 1), "the last call failed");
        assert!(!Peer::default().online());
    }

    /// The network went in the middle of a request: it ends with it, not minutes later when its time runs out.
    #[tokio::test]
    async fn request_ends_with_the_network() {
        let (_dir, a, _b) = setup("silent");
        let Net::Local(local) = &a.net else { panic!() };
        let (key, queue) = (Zeroizing::new([9; 32]), Queue::new(Zeroizing::new([8; 32])));
        let to = To::person(1, onion(&key), &queue).unwrap();
        let poll = Request::Poll { tok: [1; 32], ack: [0; 8], wait: 300 };
        let mut service = a.net.listen(&key);
        let talk = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            // The service opens a little later than the network.
            while a.net.dial(&to.at, None).await.is_err() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _first = service.recv().await;
            let cut = async {
                let held = service.recv().await;
                local.cut(true);
                held
            };
            tokio::join!(a.request(&to, &poll, || ()), cut).0
        };
        tokio::select! {
            () = a.net.run() => {}
            answer = tokio::time::timeout(Duration::from_secs(5), talk) => {
                assert_eq!(answer.unwrap(), Err(Failure::Unreachable));
            }
        }
    }

    /// The network went in the middle of a poll: the next question, through people nearby, begins with the queue in use.
    #[tokio::test]
    async fn a_cut_call_does_not_change_the_queue() {
        let (_dir, a, _b) = friends("way");
        let (_, route) = route(&a, 1).unwrap();
        let (mut ack, mut way) = ([0; 8], 0);
        assert!(
            !call(&a, 1, &route, true, &mut ack, &mut way, &mut Instant::now()).await && way == 0
        );
    }

    /// Known only through a group and visiting us: their mailbox is looked into once, not without a pause.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn a_long_visit_does_not_make_us_look_into_the_mailbox_without_end() {
        let (_dir, a, _b) = friends("visit");
        a.send_text(1, "there is something to give").unwrap();
        let ticket = Zeroizing::new([1; 48]);
        change(&a, |c| {
            c.hidden = true;
            c.place.mailbox = Some(MailTo { at: [5; 32], ticket: ticket.clone() });
        });
        a.reread();
        a.live().peer(1).polls = 1;
        let (net, own) = (a.clone(), a.clone());
        let net = tokio::spawn(async move { net.net.run().await });
        // Nobody here wakes it up when the network comes.
        a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
        let listening = tokio::spawn(async move { listen(&own, 1).await });
        for _ in 0..200 {
            if !a.live().mail.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(a.live().mail.values().map(|(fails, _)| *fails).collect::<Vec<_>>(), [1]);
        listening.abort();
        let ended = tokio::time::timeout(Duration::from_secs(5), listening).await;
        assert!(ended.is_ok(), "it never lets anybody else work");
        net.abort();
    }

    #[test]
    fn a_dead_mailbox_is_asked_more_and_more_rarely() {
        let (_dir, a, _b) = friends("dead-mailbox");
        let mailbox = Mailbox { at: [5; 32], pass: Zeroizing::new([1; 48]) };
        let to = To::own(&mailbox).unwrap();
        assert!(to.is_mailbox() && a.rests(&to).is_zero());
        a.heard(&to, false);
        let first = a.rests(&to);
        a.heard(&to, false);
        assert!(
            !first.is_zero() && a.rests(&to) <= first,
            "a request beside it is the same failure"
        );
        for _ in 0..12 {
            a.live().mail.get_mut(&to.at).unwrap().1 = Instant::now();
            a.heard(&to, false);
        }
        assert!(a.rests(&to) > first * 100);
        a.send_text(1, "waits").unwrap();
        let seq = *a.live().outbox.keys().next().unwrap();
        outbox::postpone(&a, seq, MAX_PAUSE);
        a.heard(&to, true);
        assert!(a.rests(&to).is_zero() && a.live().outbox[&seq].busy.is_none());
    }

    #[tokio::test]
    async fn journal_tells_of_a_reconnect() {
        let (_dir, a, _b) = setup("journal");
        let mut events = a.events();
        let look = async {
            a.reconnect();
            while a.journal().len() < 4 {
                events.recv().await.unwrap();
            }
        };
        tokio::select! {
            () = notes(&a) => {}
            done = tokio::time::timeout(Duration::from_secs(5), look) => done.unwrap(),
        }
        let steps: Vec<_> = a.journal().into_iter().map(|(_, step)| step).collect();
        assert_eq!(
            (steps.first(), steps.last()),
            (Some(&msgr_net::net::Step::Asked), Some(&msgr_net::net::Step::Ready))
        );
        assert!(a.journal().iter().all(|(ms, _)| ms.abs_diff(now_ms()) < 60_000));
    }

    /// With those needed only by a group we keep no poll, but letters arrive at once.
    #[tokio::test]
    async fn contacts_from_a_group_are_visited_once() {
        let (_dir, a, b) = friends("quiet");
        for c in [&a, &b] {
            change(c, |c| c.hidden = true);
            c.reread();
        }
        let wait = async |what: &str, ok: &dyn Fn() -> bool| {
            // Less than `LOOK`: a letter that only got through by waiting for the check is a failure.
            for _ in 0..200 {
                if ok() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("waited in vain: {what}");
        };
        let check = async {
            let met = |c: &Client| c.live().peer(1).tried.is_some() && c.live().peer(1).fails == 0;
            wait("meeting", &|| met(&a) && met(&b)).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let busy = |c: &Client| c.live().peer(1).polls > 0 || c.live().peer(1).calling;
            assert!(!busy(&a) && !busy(&b));
            // They may not know where we are: a reason to come once more, and it is not forgotten while they are with us.
            change(&a, |c| c.told = u32::MAX);
            a.reread();
            tokio::time::sleep(Duration::from_millis(300)).await;
            let before = a.live().peer(1).tried;
            a.live().peer(1).came(false);
            change(&a, |c| c.told = 0);
            a.reread();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(a.live().peer(1).tried, before);
            (a.live().peer(1).polls, a.live().peer(1).seen) = (0, None);
            a.wake.notify_waiters();
            wait("another visit", &|| a.live().peer(1).tried != before && met(&a)).await;
            wait("the end of it", &|| !busy(&a)).await;
            // Another reason while the first is there still: letters do not come to our own mailbox any more.
            let before = a.live().peer(1).tried;
            let visited = || {
                // The program knows that we have no mailbox, and says so again and again.
                let silent = a.live().mailbox.replace(false);
                if silent.is_none() {
                    a.wake.notify_waiters();
                }
                a.live().peer(1).tried != before && met(&a)
            };
            wait("one more visit", &visited).await;
            wait("the end of this one", &|| !busy(&a)).await;
            a.live().mailbox = None;
            // Wrote in private: the contact became an ordinary one, and a poll appeared.
            assert!(
                a.send_text(1, "привет").is_err(),
                "a deleted chat does not come back by itself"
            );
            a.show_contact(1).unwrap();
            a.send_text(1, "привет").unwrap();
            wait("letter", &|| texts(&b) == ["привет"]).await;
            wait("poll", &|| busy(&b)).await;
        };
        tokio::select! {
            _ = async { tokio::join!(a.run(), b.run()) } => {}
            () = check => {}
        }
    }

    /// Both write at once, and both polls end together: they must not yield to each other.
    #[tokio::test]
    async fn letters_that_cross_do_not_wait_for_a_check() {
        let (_dir, a, b) = friends("cross");
        let check = async {
            for n in 0..40 {
                let (text, began) = (format!("{n}"), Instant::now());
                a.send_text(1, &text).unwrap();
                tokio::time::sleep(Duration::from_millis(n % 4)).await;
                b.send_text(1, &text).unwrap();
                while [&a, &b].iter().any(|c| texts(c).last() != Some(&text)) {
                    assert!(began.elapsed() < LOOK * 4 / 5, "letter {n} waits for a check");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        };
        tokio::select! {
            _ = async { tokio::join!(a.run(), b.run()) } => {}
            () = check => {}
        }
    }

    /// A break closed both polls at once: one cannot wait to see who comes back by themselves.
    #[tokio::test]
    async fn after_a_break_nobody_waits_for_the_other() {
        let (_dir, a, b) = friends("break");
        let turn = async |cut: bool, state: State| {
            for c in [&a, &b] {
                let Net::Local(local) = &c.net else { panic!() };
                local.cut(cut);
                c.net.state().wait_for(|s| *s == state).await.unwrap();
            }
        };
        let check = async {
            turn(false, State::Ready).await;
            turn(true, State::Offline).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            for c in [&a, &b] {
                c.live().peer(1).came(true);
                c.live().peer(1).left();
            }
            a.send_text(1, "привет").unwrap();
            turn(false, State::Ready).await;
            while texts(&b).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = async { tokio::join!(a.run(), b.run()) } => {}
            done = tokio::time::timeout(LOOK * 4 / 5, check) => done.expect("a letter waits for a check"),
        }
    }

    /// The screen redraws people only when told: it must be told when they leave and when our own
    /// network goes away.
    #[tokio::test]
    async fn the_online_mark_goes_out() {
        let (_dir, a, b) = friends("mark");
        let mut events = a.events();
        // What a screen that redraws on this event would show.
        let mut sees = async |online: bool| loop {
            if let Ok(Event::Contacts) = events.recv().await
                && a.contacts().unwrap()[0].online == online
            {
                return;
            }
        };
        let Net::Local(local) = &a.net else { panic!() };
        let check = async {
            {
                let theirs = b.run();
                tokio::pin!(theirs);
                tokio::select! { () = &mut theirs => {}, () = sees(true) => {} }
                local.cut(true);
                tokio::select! { () = &mut theirs => {}, () = sees(false) => {} }
                local.cut(false);
                tokio::select! { () = &mut theirs => {}, () = sees(true) => {} }
            }
            // They are gone, and nothing else happens here.
            sees(false).await;
        };
        tokio::select! {
            _ = a.run() => {}
            done = tokio::time::timeout(GAP * 3, check) => done.expect("the mark is stuck"),
        }
    }

    /// The receipt for our news lay in a mailbox that was restarted: they look into the present one, and we do not know.
    #[test]
    fn every_second_try_goes_to_the_present_mailbox() {
        let (_dir, a, _b) = friends("lost-receipt");
        for n in 1..=2 {
            let write = |t: &mut Tx<'_>| {
                let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
                let pass = Zeroizing::new([n; 48]);
                places::change(&mut s, Some(Mailbox { at: [n; 32], pass }), false);
                t.put(m::SETTINGS, &s)?;
                let mut c = Contact::load(t, 1)?.unwrap();
                c.knows = c.knows.filter(|_| n > 1).or(Some(s.addresses.number));
                c.save(t)
            };
            a.db.write::<_, DbError>(write).unwrap();
        }
        a.reread();
        let (book, route) = route(&a, 1).unwrap_or_else(|_| panic!());
        let queue = route.send.clone().unwrap();
        let at = |tries| {
            let all = mailboxes(&a, 1, &book, &route, &queue, tries);
            all.iter().map(|(to, _)| to.at[0]).collect::<Vec<_>>()
        };
        assert_eq!((at(0), at(1), at(2)), (vec![1, 2], vec![2, 1], vec![1, 2]));
    }

    /// It has gone to the present mailbox only because the one they know was silent: it must not lie there for half a day.
    #[tokio::test]
    async fn a_letter_put_astray_is_soon_repeated() {
        let (_dir, a, _b) = friends("astray");
        let Net::Local(local) = &a.net else { panic!() };
        let (key, address) = (Zeroizing::new([7; 32]), Zeroizing::new([8; 32]));
        let store = msgr_net::mailbox::Mailbox::new(key.clone(), 64 << 20);
        let terms = msgr_net::pass::Terms { until: u32::MAX, megabytes: 50, serial: 1 };
        let pass = msgr_net::pass::issue(&key, terms).unwrap();
        let dead = Mailbox { at: [1; 32], pass: Zeroizing::new([1; 48]) };
        let alive = Mailbox { at: onion(&address), pass: Zeroizing::new(pass) };
        for (n, mailbox) in [dead, alive].into_iter().enumerate() {
            let write = |t: &mut Tx<'_>| {
                let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
                places::change(&mut s, Some(mailbox), false);
                t.put(m::SETTINGS, &s)?;
                let mut c = Contact::load(t, 1)?.unwrap();
                c.knows = c.knows.filter(|_| n > 0).or(Some(s.addresses.number));
                c.save(t)
            };
            a.db.write::<_, DbError>(write).unwrap();
        }
        a.reread();
        a.send_media(1, vec![7; 5_000], crate::model::Kind::Voice { ms: 5 }).unwrap();
        let net = Net::Local(local.clone());
        let check = async {
            // The second time the present mailbox is asked first: that does not make it the one they look into.
            let mut tries = 1;
            loop {
                let all = crate::testkit::outbox(&a);
                let left = |o: &&Outgoing| o.message.is_some() && o.tries == tries;
                if let Some(o) = all.iter().map(|(_, o)| o).find(left) {
                    // The pieces follow it, not the mailbox where such files usually go.
                    let key = m::upload(o.upload.unwrap());
                    if a.db.get::<crate::model::Upload>(&key).unwrap().unwrap().left.is_empty() {
                        let left = o.next_ms - crate::client::now_ms();
                        assert!(left <= 600_000 * u64::from(tries), "{tries}: {left}");
                        if tries == 2 {
                            return;
                        }
                        tries = 2;
                        a.live().outbox.values_mut().for_each(|i| i.next_ms = 0);
                        a.wake.notify_waiters();
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::select! {
            _ = a.run() => panic!(),
            _ = async { tokio::join!(net.run(), store.serve(&net, &address)) } => panic!(),
            done = tokio::time::timeout(GAP * 3, check) => done.expect("not put"),
        }
    }

    /// Pieces that go side by side come and fail in any order, and one that came is enough.
    #[test]
    fn a_piece_that_came_outweighs_one_that_failed() {
        let (_dir, a, _b) = friends("pieces");
        a.errands.set_on(true);
        a.live().cut = true;
        a.reached(1);
        a.come_back(1, 100);
        let batch = a.sets_out();
        a.gave(1);
        a.missed(1, None, batch);
        assert!(a.live().peer(1).answered());
        assert!(!a.live().peer(1).pause().is_zero(), "the pause of a channel stays");
        let batch = a.sets_out();
        a.live().peer(1).next = None;
        a.missed(1, None, batch);
        a.gave(1);
        assert!(a.live().peer(1).answered() && a.live().peer(1).pause().is_zero());
        a.come_back(1, 1000);
        a.missed(1, None, a.sets_out());
        assert!(a.live().peer(1).pause() < Duration::from_secs(20), "a failure is no long visit");
    }

    /// Dialling may take a minute. Whoever has left meanwhile does not stay online for it.
    #[tokio::test]
    async fn nobody_is_online_because_they_are_being_dialled() {
        let (_dir, a, _b) = friends("dialled");
        change(&a, |c| {
            (c.place.service, c.place.number) = (Some([1; 32]), c.place.number + 1);
        });
        a.reread();
        let _busy = a.polls.acquire_many(crate::client::DIALS as u32).await.unwrap();
        let until = async |ready: fn(&mut Peer) -> bool| {
            while !ready(a.live().peer(1)) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let check = async {
            until(|p| p.unknown).await;
            // The call is waiting for its turn. They come and go.
            let before = Instant::now().checked_sub(GAP - Duration::from_millis(300));
            a.live().peer(1).tried = before;
            a.wake.notify_waiters();
            until(|p| p.shown).await;
            until(|p| !p.shown).await;
            assert!(a.live().peer(1).answered(), "the call is still going on");
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = async {
                a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
                listen(&a, 1).await;
            } => panic!(),
            done = tokio::time::timeout(GAP / 2, check) => done.expect("still online"),
        }
    }

    /// The news that a story has been seen waits for its time even when the network has just come back.
    #[tokio::test]
    async fn a_view_hurries_no_visit_when_the_network_is_back() {
        let (_dir, mut a, _b) = friends("view-back");
        Arc::get_mut(&mut a).unwrap().options.pause = Duration::from_secs(3600);
        a.send_text(1, "word").unwrap();
        for (next_ms, hurries) in [(u64::MAX - 1, false), (0, true)] {
            a.live().outbox.values_mut().for_each(|i| i.next_ms = next_ms);
            a.live().peer(1).next = None;
            let back = async {
                while a.live().peer(1).next.is_none() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                () = a.net.run() => panic!(),
                () = watch(&a) => panic!(),
                done = tokio::time::timeout(Duration::from_secs(30), back) => done.unwrap(),
            }
            assert_eq!(a.live().peer(1).pause().is_zero(), hurries);
        }
    }

    /// Whoever comes to `at` finds `meets`, and then a mailbox that takes everything or, if not `kind`, hangs up.
    async fn fake(dir: &std::path::Path, at: &Onion, kind: bool, meets: impl Fn()) {
        gives(dir, at, kind.then_some(Response::Empty), meets).await;
    }

    async fn gives(dir: &std::path::Path, at: &Onion, what: Option<Response>, meets: impl Fn()) {
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let name: String = at.iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(dir.join("net").join(name), door.local_addr().unwrap().port().to_string())
            .unwrap();
        loop {
            let mut stream: msgr_net::net::Stream = Box::new(door.accept().await.unwrap().0);
            let request = link::read(&mut stream).await.unwrap();
            meets();
            if let Some(what) = &what {
                let raw = what.encode(request.reply_size()).unwrap();
                link::answer(&mut stream, &raw).await.unwrap();
            }
        }
    }

    /// The other side says something new while a letter is on its way to a mailbox.
    #[tokio::test]
    async fn news_that_comes_during_a_call_counts() {
        let (dir, a, _b) = friends("meanwhile");
        let (old, new, own) = ([1; 32], [2; 32], [3; 32]);
        let moves = |at| {
            change(&a, |c| {
                (c.place.service, c.place.number) = (None, c.place.number + 1);
                c.place.mailbox = Some(MailTo { at, ticket: Zeroizing::new([1; 48]) });
            });
        };
        moves(old);
        a.reread();
        a.send_text(1, "привет").unwrap();
        let tries = || {
            let all = crate::testkit::outbox(&a);
            all.into_iter().find(|(_, o)| o.message.is_some()).unwrap().1.tries
        };
        let seq = outbox::choose(&a, 1, FLIGHT, outbox::Taker::Call).unwrap();
        let away = || {
            moves(new);
            a.db.write(|t| outbox::reseal(&a, t, 1)).unwrap();
        };
        let check = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            deliver(&a, 1, seq).await;
            // The pause of the former mailbox is not for the new one, and the memory has not heard of it yet.
            assert_eq!(
                (tries(), outbox::choose(&a, 1, FLIGHT, outbox::Taker::Call)),
                (0, Some(seq))
            );
            // It takes the letter, and our disk does not let us note it: no reason to bring it again at once.
            a.db.full.store(true, Ordering::Relaxed);
            deliver(&a, 1, seq).await;
            a.db.full.store(false, Ordering::Relaxed);
            assert_eq!((tries(), outbox::choose(&a, 1, FLIGHT, outbox::Taker::Call)), (0, None));
            a.live().outbox.get_mut(&seq).unwrap().busy = None;
            deliver(&a, 1, seq).await;
            assert_eq!(tries(), 1);
            // Now it goes to our own one, and at this moment they come to us.
            change(&a, |c| (c.place.service, c.place.mailbox) = (Some([9; 32]), None));
            let write = |t: &mut Tx<'_>| {
                let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
                s.mailbox = Some(Mailbox { at: own, pass: Zeroizing::new([1; 48]) });
                t.put(m::SETTINGS, &s)
            };
            a.db.write::<_, DbError>(write).unwrap();
            a.reread();
            a.live().peers.clear();
            a.live().outbox.get_mut(&seq).unwrap().next_ms = 0;
            assert_eq!(outbox::choose(&a, 1, FLIGHT, outbox::Taker::Call), Some(seq));
            deliver(&a, 1, seq).await;
            let left = a.live().outbox[&seq].next_ms.saturating_sub(now_ms());
            assert!(tries() == 2 && left <= 60_000, "{} {left}", tries());
        };
        let come = || {
            a.reached(1);
            a.live().peer(1).came(true);
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = fake(&dir.0, &old, false, away) => panic!(),
            () = fake(&dir.0, &new, true, || ()) => panic!(),
            () = fake(&dir.0, &own, true, come) => panic!(),
            done = tokio::time::timeout(GAP, check) => done.expect("stuck"),
        }
    }

    /// Whoever has no room on the disk is not away: they are asked again at an even pace.
    #[tokio::test]
    async fn a_full_disk_is_not_an_absence() {
        let (_dir, a, b) = friends("no-room");
        let check = async {
            for c in [&a, &b] {
                c.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            }
            // Letters go by our own calls only when it is us who waits at the other side.
            let (from, to) = loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                match (a.live().peer(1).calling, b.live().peer(1).calling) {
                    (true, false) => break (&a, &b),
                    (false, true) => break (&b, &a),
                    _ => {}
                }
            };
            to.db.unplug();
            from.send_text(1, "привет").unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Every failure in a row would double the pause.
            let fails = from.live().peer(1).fails;
            to.db.plug();
            assert_eq!(fails, 0);
            while texts(to).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = async { tokio::join!(a.run(), b.run()) } => {}
            done = tokio::time::timeout(Duration::from_secs(8), check) => done.expect("the letter did not arrive"),
        }
    }

    /// Calls to those who are away take up to a minute each, and a group has many of them.
    #[tokio::test]
    async fn letters_to_those_who_are_here_do_not_queue_behind_the_others() {
        let (_dir, a, b) = friends("queue");
        let check = async {
            let (from, to) = loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                match (a.live().peer(1).calling, b.live().peer(1).calling) {
                    (true, false) => break (&a, &b),
                    (false, true) => break (&b, &a),
                    _ => {}
                }
            };
            let _busy = from.dials.acquire_many(6).await.unwrap();
            from.send_text(1, "привет").unwrap();
            while texts(to).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = async { tokio::join!(a.run(), b.run()) } => {}
            done = tokio::time::timeout(Duration::from_secs(8), check) => done.expect("it waits"),
        }
    }

    /// We were still calling them when they came themselves.
    #[tokio::test]
    async fn whoever_comes_does_not_wait_for_the_end_of_our_call() {
        let (dir, a, _b) = friends("rings");
        let at = a.db.get::<Contact>(&m::contact(1)).unwrap().unwrap().place.service.unwrap();
        // Nobody picks up.
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let name: String = at.iter().map(|b| format!("{b:02x}")).collect();
        let port = door.local_addr().unwrap().port().to_string();
        std::fs::write(dir.0.join("net").join(name), port).unwrap();
        a.send_text(1, "привет").unwrap();
        let check = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            // The second time we have not noticed that they were away: only the new wait tells it.
            for _ in 0..2 {
                let seq = outbox::choose(&a, 1, FLIGHT, outbox::Taker::Call).unwrap();
                let comes = async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    a.reached(1);
                    *a.live().waits.entry((1, false)).or_default() += 1;
                    a.wake.notify_waiters();
                };
                let call = tokio::time::timeout(GAP + Duration::from_secs(5), deliver(&a, 1, seq));
                tokio::join!(call, comes).0.expect("it rings on");
                assert_eq!(outbox::choose(&a, 1, FLIGHT, outbox::Taker::Poll), Some(seq));
                a.live().outbox.get_mut(&seq).unwrap().release();
            }
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = check => {}
        }
    }

    /// Somebody known only from a group answers sooner than their mailbox. We ask both once and leave them alone.
    #[tokio::test]
    async fn a_slow_mailbox_is_not_asked_without_end() {
        let (dir, a, _b) = friends("slow-mailbox");
        let (person, slow) = ([1; 32], [2; 32]);
        change(&a, |c| {
            c.hidden = true;
            (c.place.service, c.place.number) = (Some(person), c.place.number + 1);
            c.place.mailbox = Some(MailTo { at: slow, ticket: Zeroizing::new([1; 48]) });
        });
        a.reread();
        let (calls, looks) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let mailbox = async {
            let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let name: String = slow.iter().map(|b| format!("{b:02x}")).collect();
            let port = door.local_addr().unwrap().port();
            std::fs::write(dir.0.join("net").join(name), port.to_string()).unwrap();
            loop {
                let mut stream: msgr_net::net::Stream = Box::new(door.accept().await.unwrap().0);
                let request = link::read(&mut stream).await.unwrap();
                tokio::time::sleep(Duration::from_millis(500)).await;
                let raw = Response::Empty.encode(request.reply_size()).unwrap();
                link::answer(&mut stream, &raw).await.unwrap();
                looks.set(looks.get() + 1);
            }
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = fake(&dir.0, &person, true, || calls.set(calls.get() + 1)) => panic!(),
            () = mailbox => panic!(),
            () = async {
                a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
                listen(&a, 1).await;
            } => panic!(),
            () = tokio::time::sleep(GAP * 2 + Duration::from_secs(3)) => {}
        }
        let queues = a.db.get::<Contact>(&m::contact(1)).unwrap().unwrap().inboxes().unwrap().len();
        assert_eq!((calls.get(), looks.get()), (1, queues));
        assert!(!a.live().peer(1).calling, "whoever is not asked is not here");
    }

    /// Whoever gives the same letter again and again would keep our radio awake.
    #[tokio::test]
    async fn the_same_letter_again_is_a_reason_for_a_pause() {
        let (dir, a, _b) = friends("same-again");
        let at = [7; 32];
        change(&a, |c| {
            (c.place.service, c.place.number) = (Some(at), c.place.number + 1);
            c.place.mailbox = Some(MailTo { at, ticket: Zeroizing::new([1; 48]) });
        });
        a.reread();
        let asked = std::cell::Cell::new(0);
        let meets = || asked.set(asked.get() + 1);
        let what = Some(Response::Record(vec![9; msgr_net::store::ENVELOPE]));
        let check = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            let way = || route(&a, 1).unwrap().1;
            let queues = way().recv.len() + way().late.len() + way().knock.iter().count();
            assert!(check_mailbox(&a, 1, way()).await);
            assert_eq!(asked.get(), 2 * queues);
            let (mut ack, mut turn, mut made) = ([0; 8], 0, Instant::now());
            for waits in [false, true] {
                assert!(call(&a, 1, &way(), false, &mut ack, &mut turn, &mut made).await);
                assert_eq!(a.live().peer(1).next.is_some(), waits);
            }
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = gives(&dir.0, &at, what, meets) => panic!(),
            done = tokio::time::timeout(Duration::from_secs(20), check) => done.unwrap(),
        }
    }

    /// A piece that was on its way when its file was taken back may land after the order to clear it away.
    #[tokio::test]
    async fn a_file_taken_back_in_the_middle_is_cleared_away_twice() {
        for (name, left) in [("cleared-twice", vec![0]), ("cleared-whole", vec![])] {
            cleared_twice(name, left).await;
        }
    }

    async fn cleared_twice(name: &str, left: Vec<u16>) {
        let (dir, a, _b) = friends(name);
        let theirs = [5; 32];
        let mailbox = MailTo { at: theirs, ticket: Zeroizing::new([1; 48]) };
        change(&a, |c| {
            (c.place.service, c.place.number) = (None, c.place.number + 1);
            c.place.mailbox = Some(mailbox.clone());
        });
        a.reread();
        a.send_media(1, vec![1; 100], m::Kind::Photo { width: 1, height: 1 }).unwrap();
        let (key, u) = a.db.scan::<m::Upload>(&m::uploads()).unwrap().remove(0);
        a.db.write(|t| t.put(&key, &m::Upload { round: 1, left, next_ms: u64::MAX, ..u })).unwrap();
        let (asked, told) = (std::cell::Cell::new(0), tokio::sync::Notify::new());
        let check = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            // The first time it cannot be written: the file is still needed, and there are not four orders in the end.
            a.db.full.store(true, Ordering::Relaxed);
            a.remove_contact(1).unwrap_err();
            a.db.full.store(false, Ordering::Relaxed);
            tokio::time::sleep(a.options.pause * 2).await;
            assert_eq!(asked.get(), 0);
            a.remove_contact(1).unwrap();
            // Calls to those who are away do not hold it up.
            let _busy = a.dials.acquire_many(crate::client::DIALS as u32).await.unwrap();
            told.notified().await;
            let first = Instant::now();
            told.notified().await;
            assert!(first.elapsed() > a.options.pause * 3, "{:?}", first.elapsed());
            tokio::time::sleep(a.options.pause * 8).await;
            assert_eq!(asked.get(), 2);
            // One that has just been silent is not called for that.
            let rests = (1, Instant::now() + Duration::from_secs(60));
            a.live().mail.insert(theirs, rests);
            let boxes = vec![(To::mailbox(1, &mailbox).unwrap(), true)];
            let (key, at, again) = ([9; 32].into(), Instant::now(), false);
            a.live().drops.push(crate::client::Unwanted { boxes, key, at, again });
            a.wake.notify_waiters();
            tokio::time::sleep(a.options.pause * 8).await;
            assert!(asked.get() == 2 && a.live().drops.is_empty());
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = crate::attachments::run(&a) => panic!(),
            () = fake(&dir.0, &theirs, true, || {
                asked.set(asked.get() + 1);
                told.notify_one();
            }) => panic!(),
            done = tokio::time::timeout(Duration::from_secs(20), check) => done.unwrap(),
        }
    }

    /// Somebody from a group is back from a copy and knows us only by the handshake. Nothing has come from there yet, and we go
    /// on asking, but not without a pause.
    #[tokio::test]
    async fn whoever_is_back_from_a_copy_is_asked_until_they_know_us() {
        let (dir, a, _b) = friends("back-in-group");
        let person = [1; 32];
        a.send_text(1, "лежит в ящике").unwrap();
        let seq = *a.live().outbox.keys().next().unwrap();
        let far = now_ms() + 3_600_000;
        // They were away, and the letter has gone into a mailbox: into ours or not.
        let stored = |ours| {
            let mut live = a.live();
            live.peer(1).fails = 1;
            let item = live.outbox.get_mut(&seq).unwrap();
            (item.next_ms, item.ours) = (far, ours);
        };
        let next = || a.live().outbox[&seq].next_ms;
        change(&a, |c| {
            c.hidden = true;
            (c.place.service, c.place.number) = (Some(person), c.place.number + 1);
        });
        // Without a service of our own there are no calls but for a reason.
        let only_mailbox = |t: &mut Tx<'_>| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            let pass = Zeroizing::new([1; 48]);
            (s.direct, s.mailbox) = (false, Some(Mailbox { at: [3; 32], pass }));
            t.put(m::SETTINGS, &s)
        };
        a.db.write::<_, DbError>(only_mailbox).unwrap();
        a.reread();
        let asked = std::cell::Cell::new(0);
        let service = async {
            let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let name: String = person.iter().map(|b| format!("{b:02x}")).collect();
            let port = door.local_addr().unwrap().port();
            std::fs::write(dir.0.join("net").join(name), port.to_string()).unwrap();
            loop {
                let mut stream: msgr_net::net::Stream = Box::new(door.accept().await.unwrap().0);
                let request = link::read(&mut stream).await.unwrap();
                asked.set(asked.get() + 1);
                // At first they know us. Then the queue of letters is not known, the one of the handshake is, and lies empty.
                let reply = if asked.get() > 1 && asked.get() % 2 == 0 {
                    Response::Refused
                } else {
                    Response::Empty
                };
                let raw = reply.encode(request.reply_size()).unwrap();
                link::answer(&mut stream, &raw).await.unwrap();
            }
        };
        let check = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            let away = async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert_eq!(asked.get(), 1, "one visit is enough");
                // A reason to go there again.
                stored(true);
                a.live().mailbox = Some(false);
                a.wake.notify_waiters();
                tokio::time::sleep(Duration::from_secs(2)).await;
                assert!(next() == far && a.live().peer(1).fails == 0);
                // The reason for the visits is gone, and nothing waits for them: what they have begun goes on.
                let kept = std::mem::take(&mut a.live().outbox);
                a.live().mailbox = None;
                a.wake.notify_waiters();
                let before = asked.get();
                tokio::time::sleep(Duration::from_secs(1)).await;
                assert!(asked.get() > before + 4, "{} and no more", asked.get() - before);
                a.live().outbox = kept;
            };
            tokio::select! {
                () = listen(&a, 1) => panic!(),
                () = away => {}
            }
            // Our queue is changing: they refuse the new one and answer on the former. That is an ordinary answer.
            let mut route = route(&a, 1).ok().unwrap().1;
            route.recv.extend(route.recv.clone());
            asked.set(asked.get() | 1);
            stored(false);
            assert!(call(&a, 1, &route, true, &mut [0; 8], &mut 0, &mut Instant::now()).await);
            assert!(next() < far, "it waits for hours though they are here");
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = service => panic!(),
            () = check => {}
        }
        // A pause is 50 ms here.
        assert!((7..200).contains(&asked.get()), "{} requests", asked.get());
    }

    /// The first question after a start is short: only the answer says that they know us, and letters may be waiting for
    /// that. One that only confirms what was taken is short too: without a service of our own the rest goes to our mailbox.
    #[tokio::test]
    async fn nobody_waits_for_minutes_without_need() {
        for (name, direct) in [("with-service", true), ("only-mailbox", false)] {
            let (dir, a, _b) = friends(name);
            let person = [1; 32];
            a.send_text(1, "ждёт").unwrap();
            change(&a, |c| {
                (c.place.service, c.place.number) = (Some(person), c.place.number + 1);
            });
            let write = |t: &mut Tx<'_>| {
                let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
                let pass = Zeroizing::new([1; 48]);
                (s.direct, s.mailbox) = (direct, Some(Mailbox { at: [3; 32], pass }));
                t.put(m::SETTINGS, &s)
            };
            a.db.write::<_, DbError>(write).unwrap();
            a.reread();
            let waits = std::cell::RefCell::new(Vec::new());
            let service = async {
                let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let name: String = person.iter().map(|b| format!("{b:02x}")).collect();
                let port = door.local_addr().unwrap().port();
                std::fs::write(dir.0.join("net").join(name), port.to_string()).unwrap();
                loop {
                    let mut stream: msgr_net::net::Stream =
                        Box::new(door.accept().await.unwrap().0);
                    let request = link::read(&mut stream).await.unwrap();
                    let Request::Poll { wait, .. } = request else { panic!() };
                    waits.borrow_mut().push(wait);
                    let first = waits.borrow().len() == 1;
                    let reply = if first {
                        Response::Record(vec![7; msgr_net::store::ENVELOPE])
                    } else {
                        Response::Empty
                    };
                    let raw = reply.encode(request.reply_size()).unwrap();
                    link::answer(&mut stream, &raw).await.unwrap();
                }
            };
            let check = async {
                a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
                let _ = tokio::time::timeout(Duration::from_secs(1), listen(&a, 1)).await;
            };
            tokio::select! {
                () = a.net.run() => panic!(),
                () = service => panic!(),
                () = check => {}
            }
            let waits = waits.borrow();
            assert_eq!(waits[0], 0, "{name}");
            assert!(if direct { waits[1] > 0 } else { waits[1..] == [0] }, "{name}: {waits:?}");
        }
    }

    #[test]
    fn two_questions_at_the_same_moment_mean_the_same_end() {
        for now in PERIOD..PERIOD * 2 {
            let all: Vec<_> = (0..20).map(|_| u64::from(stay(now))).collect();
            let least = all.iter().min().unwrap();
            assert!(
                all.iter().all(|wait| *wait >= SHORT && wait - least <= SPREAD),
                "{now}: {all:?}"
            );
        }
    }

    /// Whoever lives by a mailbox alone cannot be called. Their letter says that they are here, and that holds for a moment.
    #[tokio::test]
    async fn who_has_no_service_is_here_after_a_letter() {
        let (_dir, a, _b) = friends("no-service");
        change(&a, |c| {
            (c.place.service, c.place.number) = (None, c.place.number + 1);
        });
        a.reread();
        let check = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!a.live().peer(1).online());
            a.known(1);
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(a.live().peer(1).online());
        };
        let here = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            listen(&a, 1).await;
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = here => panic!(),
            () = check => {}
        }
    }

    /// Whoever is back from a copy says only that they are here. A step of the handshake goes to them soon, a letter stays in
    /// its mailbox until they know us, however many signs of them come before.
    #[test]
    fn a_letter_waits_until_they_know_us() {
        let (_dir, a, _b) = friends("known-again");
        a.send_text(1, "письмо").unwrap();
        a.send_text(1, "шаг").unwrap();
        let [letter, step] = *a.live().outbox.keys().copied().collect::<Vec<_>>() else { panic!() };
        let far = now_ms() + 3_600_000;
        let away = |next| {
            let mut live = a.live();
            (live.peer(1).fails, live.peer(1).unknown) = (1, true);
            live.outbox.values_mut().for_each(|i| i.next_ms = next);
            live.outbox.get_mut(&step).unwrap().handshake = true;
        };
        let next = |seq| a.live().outbox[&seq].next_ms;
        away(far);
        a.reached(1);
        a.reached(1);
        assert!(next(letter) == far && next(step) < far && a.live().peer(1).unknown);
        assert!(a.live().peer(1).refused > 0, "the next question is a short one");
        a.known(1);
        assert!(next(letter) < far && !a.live().peer(1).unknown);
        assert_eq!(a.live().peer(1).refused, 0, "there is nothing to ask any more");
        // They were not away since: there is nothing to hurry.
        a.live().outbox.get_mut(&letter).unwrap().next_ms = far;
        a.known(1);
        assert_eq!(next(letter), far);
        // Given up for the network: it waits only for people nearby.
        away(u64::MAX);
        a.known(1);
        assert_eq!(next(letter), u64::MAX);
    }

    /// Our own mailbox falls silent while a look into theirs is under way: that is a reason for one more call, not for a rush.
    #[tokio::test]
    async fn a_long_look_does_not_make_us_call_without_end() {
        let (dir, a, _b) = friends("long-look");
        let (person, slow) = ([1; 32], [2; 32]);
        change(&a, |c| {
            c.hidden = true;
            (c.place.service, c.place.number) = (Some(person), c.place.number + 1);
            c.place.mailbox = Some(MailTo { at: slow, ticket: Zeroizing::new([1; 48]) });
        });
        a.reread();
        let (calls, ready) = (std::cell::Cell::new(0), tokio::sync::Notify::new());
        let name: String = slow.iter().map(|b| format!("{b:02x}")).collect();
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = door.local_addr().unwrap().port();
        std::fs::write(dir.0.join("net").join(name), port.to_string()).unwrap();
        let check = async {
            a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
            ready.notify_one();
            // It takes the question and does not answer.
            let _held = door.accept().await.unwrap();
            while calls.get() == 0 || a.live().peer(1).calling {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            a.live().mailbox = Some(false);
            a.wake.notify_waiters();
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!((2..4).contains(&calls.get()), "{} calls", calls.get());
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = fake(&dir.0, &person, true, || calls.set(calls.get() + 1)) => panic!(),
            () = async { ready.notified().await; listen(&a, 1).await } => panic!(),
            done = tokio::time::timeout(Duration::from_secs(20), check) => done.unwrap(),
        }
    }

    /// A look that the network has broken off is none: it is repeated as soon as the network is back, not in half an hour.
    #[tokio::test]
    async fn a_look_broken_off_with_the_network_is_repeated() {
        let (dir, a, _b) = friends("broken-look");
        let (person, slow) = ([1; 32], [2; 32]);
        change(&a, |c| {
            c.hidden = true;
            (c.place.service, c.place.number) = (Some(person), c.place.number + 1);
            c.place.mailbox = Some(MailTo { at: slow, ticket: Zeroizing::new([1; 48]) });
        });
        a.reread();
        let Net::Local(local) = &a.net else { panic!() };
        let mut state = a.net.state();
        let mut wait = async |now| _ = state.wait_for(|s| *s == now).await.unwrap();
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let name: String = slow.iter().map(|b| format!("{b:02x}")).collect();
        let port = door.local_addr().unwrap().port();
        std::fs::write(dir.0.join("net").join(name), port.to_string()).unwrap();
        let check = async {
            // The service of the contact is not there, or it is and has been visited already.
            for _ in 0..3 {
                let mut stream: msgr_net::net::Stream = Box::new(door.accept().await.unwrap().0);
                link::read(&mut stream).await.unwrap();
                local.cut(true);
                wait(State::Offline).await;
                local.cut(false);
                wait(State::Ready).await;
            }
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = async { tokio::join!(watch(&a), listen(&a, 1)); } => panic!(),
            done = tokio::time::timeout(Duration::from_secs(60), check) => done.unwrap(),
        }
    }

    /// Somebody whose service opens and hangs up is not here, though their mailbox has not answered yet.
    #[tokio::test]
    async fn whoever_hangs_up_is_not_online() {
        let (dir, a, _b) = friends("hangs-up");
        let (person, slow) = ([1; 32], [2; 32]);
        change(&a, |c| {
            (c.place.service, c.place.number) = (Some(person), c.place.number + 1);
            c.place.mailbox = Some(MailTo { at: slow, ticket: Zeroizing::new([1; 48]) });
        });
        a.reread();
        let calls = std::cell::Cell::new(0);
        let name: String = slow.iter().map(|b| format!("{b:02x}")).collect();
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = door.local_addr().unwrap().port();
        std::fs::write(dir.0.join("net").join(name), port.to_string()).unwrap();
        // It takes the calls and never says anything.
        let check = async {
            let _held = door.accept().await.unwrap();
            while calls.get() == 0 || a.live().peer(1).calling || a.live().peer(1).fails == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(!a.live().peer(1).answered());
            // They come and go while the mailbox is still silent.
            let shown = async |now: bool| {
                while a.live().peer(1).shown != now {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            shown(false).await;
            a.live().peer(1).came(true);
            a.reached(1);
            shown(true).await;
            {
                let mut live = a.live();
                live.peer(1).left();
                let before = Instant::now().checked_sub(GAP - Duration::from_millis(300));
                (live.peer(1).seen, live.peer(1).tried) = (before, before);
            }
            a.wake.notify_waiters();
            shown(false).await;
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = fake(&dir.0, &person, false, || calls.set(calls.get() + 1)) => panic!(),
            () = async {
                a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
                listen(&a, 1).await;
            } => panic!(),
            done = tokio::time::timeout(GAP, check) => done.expect("still here"),
        }
    }

    /// That it opens says nothing: one that always hangs up would be called every 15 seconds for ever.
    #[tokio::test]
    async fn whoever_hangs_up_is_called_less_and_less() {
        let (dir, a, _b) = friends("hangs-up-again");
        let person = [1; 32];
        change(&a, |c| {
            (c.place.service, c.place.number) = (Some(person), c.place.number + 1);
        });
        a.reread();
        let calls = std::cell::Cell::new(0);
        let check = async {
            while a.live().peer(1).fails < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(calls.get() >= 4 && !a.live().peer(1).answered());
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = fake(&dir.0, &person, false, || calls.set(calls.get() + 1)) => panic!(),
            () = async {
                a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
                listen(&a, 1).await;
            } => panic!(),
            done = tokio::time::timeout(GAP * 3, check) => done.expect("as often as before"),
        }
    }

    /// Our own mailbox was silent for a while. A letter that it takes says that it is back.
    #[tokio::test]
    async fn a_mailbox_that_is_back_is_asked_at_once() {
        let (dir, a, _b) = friends("is-back");
        let own = [3; 32];
        let write = |t: &mut Tx<'_>| {
            let mut s: Settings = t.get(m::SETTINGS)?.unwrap();
            s.mailbox = Some(Mailbox { at: own, pass: Zeroizing::new([1; 48]) });
            t.put(m::SETTINGS, &s)
        };
        a.db.write::<_, DbError>(write).unwrap();
        a.reread();
        let calls = std::cell::Cell::new(0);
        let until = async |n: u32| {
            while calls.get() < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let check = async {
            // The next pause is from 1.6 to 4.8 seconds.
            until(6).await;
            let own = To::own(&Mailbox { at: own, pass: Zeroizing::new([1; 48]) }).unwrap();
            // The sixth failure may be noted only after the first of these words.
            let back = async {
                loop {
                    a.heard(&own, true);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                () = until(7) => {}
                () = back => {}
                () = tokio::time::sleep(Duration::from_millis(1500)) => panic!("it sleeps on"),
            }
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = fake(&dir.0, &own, false, || calls.set(calls.get() + 1)) => panic!(),
            () = async {
                a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
                fetch(&a, 0).await;
            } => panic!(),
            done = tokio::time::timeout(GAP * 3, check) => done.expect("stuck"),
        }
    }

    /// Our own mailbox gives the same letter though it has heard that we have it.
    #[tokio::test]
    async fn a_mailbox_that_goes_round_is_left_alone_for_a_while() {
        let (dir, a, _b) = friends("goes-round");
        let own = [3; 32];
        let mailbox = Mailbox { at: own, pass: Zeroizing::new([1; 48]) };
        a.change_settings(|s| {
            s.mailbox = Some(mailbox);
            Ok(())
        })
        .unwrap();
        a.reread();
        let calls = std::cell::Cell::new(0);
        let what = Some(Response::Record(vec![9; msgr_net::store::ENVELOPE]));
        tokio::select! {
            () = a.net.run() => panic!(),
            () = gives(&dir.0, &own, what, || calls.set(calls.get() + 1)) => panic!(),
            () = async {
                a.net.state().wait_for(|s| *s == State::Ready).await.unwrap();
                fetch(&a, 0).await;
            } => panic!(),
            () = tokio::time::sleep(Duration::from_secs(3)) => {}
        }
        assert!((2..12).contains(&calls.get()), "{}", calls.get());
    }

    /// The one who deleted us answers a call at once, but there is no point in calling them every 15 seconds.
    #[test]
    fn refusals_make_calls_rarer_though_the_peer_answers() {
        let (_dir, a, _b) = friends("refusals");
        // There is no network in this test, and without one failures are not counted: let there be people nearby.
        a.errands.set_on(true);
        a.live().cut = true;
        let pause = |refused| {
            a.reached(1);
            a.live().peer(1).refused = refused;
            a.missed(1, None, a.sets_out());
            a.live().peer(1).pause()
        };
        let first = pause(0);
        assert!(first <= a.options.pause * 2);
        assert!(pause(1) <= a.options.pause * 2, "the refusal is this very failure");
        assert!(pause(7) >= a.options.pause * 31);
        a.live().peer(1).came(true);
        assert!(pause(0) <= a.options.pause * 2, "it came by itself, so they know");

        // Of two calls that went side by side the slower one ends after the pause that the other has begun.
        a.reached(1);
        let slow = a.sets_out();
        a.missed(1, None, a.sets_out());
        a.live().peer(1).next = None;
        a.missed(1, None, slow);
        assert_eq!(a.live().peer(1).fails, 1);
        a.missed(1, None, a.sets_out());
        assert_eq!(a.live().peer(1).fails, 2);
        // They came themselves while a call to them was still ringing.
        let slow = a.sets_out();
        a.reached(1);
        a.missed(1, None, slow);
        assert_eq!(a.live().peer(1).fails, 0);

        // A call to an address they have left says nothing about the new one.
        let now = a.book().unwrap().routes[&1].place.service.unwrap();
        a.reached(1);
        a.missed(1, Some([9; 32]), a.sets_out());
        assert!(a.live().peer(1).answered() && a.former(1, [9; 32]) && !a.former(1, now));
        a.missed(1, Some(now), a.sets_out());
        assert!(!a.live().peer(1).answered() && !a.live().peer(1).pause().is_zero());
        a.send_text(1, "раз").unwrap();
        let seq = outbox::choose(&a, 1, GAP, outbox::Taker::Call).unwrap();
        outbox::postpone(&a, seq, REFUSED);
        assert_eq!(outbox::waiting(&a, 1).0, 0);
        a.anew(1);
        assert!(!a.live().peer(1).answered() && a.live().peer(1).pause().is_zero());
        assert_eq!(outbox::waiting(&a, 1).0, 1, "refused at the former address");
    }
}
