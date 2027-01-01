//! §8: the mailbox. Holds other people's envelopes and chunks in memory only; if they are lost, the sender
//! sends them again. To whom and from whom the letters are is seen only as numbers of the pass and the ticket.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Bound;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;

use crate::crypto::{Key, random};
use crate::link::{Once, answer, gone, mark, now, open_request, read, seal_reply};
use crate::net::{Net, Stream};
use crate::pass::{OWNER, Terms, by_hint, check_pass, check_ticket, errand_key};
use crate::store::{
    Born, CHUNK, ChunkId, ENVELOPE, Hint, MAX_BLOCKED, Pass, PassName, RecordId, Request, Response,
    Ticket, Token, record_id,
};
use crate::{Error, Result};

const KEEP: Duration = Duration::from_secs(14 * 86_400);
/// A story lives no longer, whatever became of its author.
const STORY: Duration = Duration::from_secs(86_400);
/// A stream is not held without a reply longer than this: the network would break it anyway.
const MAX_WAIT: u16 = 600;
/// Long waits of one owner.
const WAITS: usize = 4;
const MAX_STREAMS: usize = 4096;
/// One writer takes at most a quarter of the box: the others can still get their letters in.
const SHARE: usize = 4;

/// Whose box it is and who put it there.
type Who = (Terms, u64);

struct Letter {
    who: Who,
    id: RecordId,
    data: Vec<u8>,
    at: Instant,
}

#[derive(Default)]
struct Account {
    /// Every writer has a queue of their own, and we give from them in turn: one writer's pile of letters does not hold
    /// up the others.
    letters: BTreeMap<u64, VecDeque<Letter>>,
    turn: u64,
    used: HashMap<u64, usize>,
    /// The owner wants nothing more from these.
    blocked: Vec<u64>,
}

impl Account {
    fn next(&self) -> Option<&Letter> {
        let after = self.letters.range((Bound::Excluded(self.turn), Bound::Unbounded));
        after.chain(&self.letters).find_map(|(_, letters)| letters.front())
    }

    /// An acknowledged letter. The reader has not seen the others yet.
    fn take(&mut self, ack: &RecordId) -> Option<Letter> {
        let (writer, letters) =
            self.letters.iter_mut().find(|(_, l)| l.front().is_some_and(|l| l.id == *ack))?;
        self.turn = *writer;
        letters.pop_front()
    }
}

struct File {
    owner: Who,
    /// So many chunks have their room, those that have not come yet too: otherwise several files begun at once would fill
    /// the mailbox, and none of them could ever be finished.
    count: u16,
    chunks: BTreeMap<u16, Vec<u8>>,
    at: Instant,
}

/// A story is named together with its owner: whoever has its key and a pass of their own cannot take the name.
type Story = (PassName, ChunkId);

#[derive(Default)]
struct State {
    used: usize,
    accounts: HashMap<Terms, Account>,
    /// Letters of the owner themself: contacts come for them on their own.
    left: HashMap<Token, VecDeque<Letter>>,
    files: HashMap<ChunkId, File>,
    stories: HashMap<Story, File>,
    /// Owners who are waiting for letters right now.
    /// Every wait has a bell of its own, the oldest first.
    waiting: HashMap<Terms, VecDeque<Arc<Notify>>>,
}

impl State {
    /// How much more can be left for this owner.
    fn room(&self, terms: &Terms, max: usize) -> usize {
        let quota = (terms.megabytes as usize).saturating_mul(1 << 20);
        let all: usize = self.accounts.get(terms).map_or(0, |a| a.used.values().sum());
        max.saturating_sub(self.used).min(quota.saturating_sub(all))
    }

    /// Takes room or refuses.
    fn take(&mut self, (terms, writer): Who, size: usize, max: usize) -> bool {
        let quota = (terms.megabytes as usize).saturating_mul(1 << 20);
        // Nothing is created until accepted: otherwise refusals would pile up as empty records.
        let account = self.accounts.get(&terms);
        if account.is_some_and(|a| a.blocked.contains(&writer)) {
            return false;
        }
        let used = account.and_then(|a| a.used.get(&writer)).copied().unwrap_or(0);
        // What the owner left themself must not close the box to letters for them.
        let share = if writer == OWNER { quota / 2 } else { quota / SHARE };
        let fits = self.room(&terms, max) >= size && used + size <= share;
        if fits {
            *self.accounts.entry(terms).or_default().used.entry(writer).or_default() += size;
            self.used += size;
        }
        fits
    }

    fn free(&mut self, (terms, writer): Who, size: usize) {
        self.used = self.used.saturating_sub(size);
        let Some(account) = self.accounts.get_mut(&terms) else { return };
        if let Some(used) = account.used.get_mut(&writer) {
            *used = used.saturating_sub(size);
            if *used == 0 {
                account.used.remove(&writer);
            }
        }
        account.letters.retain(|_, letters| !letters.is_empty());
        if account.used.is_empty() && account.blocked.is_empty() {
            self.accounts.remove(&terms);
        }
    }

    /// The owner closed the box to these numbers: everything from them disappears at once.
    fn block(&mut self, terms: Terms, blocked: &[u64]) {
        let known = self.accounts.get(&terms).map_or(&[][..], |a| &a.blocked);
        if known == blocked {
            return;
        }
        let account = self.accounts.entry(terms).or_default();
        account.blocked = blocked.to_vec();
        let gone: Vec<Letter> =
            blocked.iter().filter_map(|w| account.letters.remove(w)).flatten().collect();
        let ours = |f: &File| f.owner.0 == terms && blocked.contains(&f.owner.1);
        let files: Vec<_> = self.files.iter().filter(|(_, f)| ours(f)).map(|(k, _)| *k).collect();
        files.iter().for_each(|id| self.drop_file(id));
        gone.into_iter().for_each(|l| self.free(l.who, l.data.len()));
    }

    fn drop_file(&mut self, id: &ChunkId) {
        if let Some(file) = self.files.remove(id) {
            self.free(file.owner, usize::from(file.count) * CHUNK);
        }
    }

    fn drop_story(&mut self, name: &Story) {
        if let Some(story) = self.stories.remove(name) {
            self.free(story.owner, usize::from(story.count) * CHUNK);
        }
    }

    /// Stories take three quarters of the owner's half at most: letters must still find room there.
    fn holds_story(&self, terms: &Terms, count: u16) -> bool {
        let ours = self.stories.values().filter(|f| f.owner.0 == *terms);
        let used: usize = ours.map(|f| usize::from(f.count)).sum();
        let quota = (terms.megabytes as usize).saturating_mul(1 << 20);
        (used + usize::from(count)) * CHUNK <= quota / 8 * 3
    }

    fn sweep(&mut self) {
        let mut freed = Vec::new();
        let kept = self.accounts.values_mut().flat_map(|a| a.letters.values_mut());
        for letters in kept.chain(self.left.values_mut()) {
            while let Some(l) = letters.pop_front_if(|l| l.at.elapsed() > KEEP) {
                freed.push((l.who, l.data.len()));
            }
        }
        self.left.retain(|_, letters| !letters.is_empty());
        // The pass has expired: there is no one left to close this box to.
        self.accounts.retain(|terms, a| !a.used.is_empty() || terms.until >= today());
        let late = |f: &File| f.at.elapsed() > KEEP;
        let files: Vec<_> = self.files.iter().filter(|(_, f)| late(f)).map(|(k, _)| *k).collect();
        files.iter().for_each(|id| self.drop_file(id));
        let late = self.stories.iter().filter(|(_, f)| f.at.elapsed() > STORY);
        let late: Vec<_> = late.map(|(name, _)| *name).collect();
        late.iter().for_each(|name| self.drop_story(name));
        freed.into_iter().for_each(|(who, size)| self.free(who, size));
    }
}

pub struct Mailbox {
    key: Key,
    max_bytes: usize,
    state: Mutex<State>,
    once: Once,
    born: Born,
}

fn today() -> u32 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u32::try_from(now.as_secs() / 86_400).unwrap_or(u32::MAX)
}

impl Mailbox {
    pub fn new(key: Key, max_bytes: usize) -> Arc<Self> {
        // Without randomness only a restart goes unnoticed. Zeros would ask nothing.
        let born = random().unwrap_or([1; 8]);
        Arc::new(Self { key, max_bytes, state: Mutex::default(), once: Once::default(), born })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bytes taken and owners with letters or chunks.
    pub fn load(&self) -> (usize, usize) {
        let state = self.state();
        (state.used, state.accounts.values().filter(|a| !a.used.is_empty()).count())
    }

    /// Accepts requests at the address with this key until the future is cancelled.
    pub async fn serve(self: &Arc<Self>, net: &Net, address: &Key) {
        let mut incoming = net.listen(address);
        let places = Arc::new(Semaphore::new(MAX_STREAMS));
        let mut tasks = JoinSet::new();
        let mut sweep = tokio::time::interval(Duration::from_secs(600));
        loop {
            tokio::select! {
                got = incoming.recv() => {
                    let Some(stream) = got else { return };
                    // No free places: the stream is closed, the other side will try again.
                    let Ok(place) = places.clone().try_acquire_owned() else { continue };
                    let mailbox = self.clone();
                    tasks.spawn(async move {
                        let _place = place;
                        mailbox.talk(stream).await;
                    });
                }
                Some(_) = tasks.join_next() => {}
                _ = sweep.tick() => self.state().sweep(),
            }
        }
    }

    async fn talk(&self, mut stream: Stream) {
        let Ok(request) = read(&mut stream).await else { return };
        let raw = match request {
            Request::Sealed { hint, nonce, body } => self.sealed(&hint, &nonce, &body),
            request => {
                let reply = self.wait(&request, &mut stream).await;
                reply.encode(request.reply_size())
            }
        };
        if let Ok(raw) = raw {
            let _ = answer(&mut stream, &raw).await;
        }
    }

    fn sealed(&self, hint: &Hint, nonce: &[u8; 12], body: &[u8]) -> Result<Vec<u8>> {
        let key = errand_key(&by_hint(&self.key, hint, today())?)?;
        let (request, mark) = (open_request(&key, hint, nonce, body, now())?, mark(hint, nonce));
        let Some(turn) = self.once.first(&mark) else {
            return self.once.reply(&mark).ok_or(Error::Format);
        };
        let reply = self.answer(&request, true);
        let reply = seal_reply(&key, nonce, request.reply_size(), &reply)?;
        turn.done(&reply);
        Ok(reply)
    }

    /// Replies, and if there is nothing to read, waits as long as asked. Only a pass allows waiting: otherwise
    /// outsiders would take all the places.
    async fn wait(&self, request: &Request, stream: &mut Stream) -> Response {
        let Request::Fetch { pass, wait: wait @ 1.., .. } = request else {
            return self.handle(request);
        };
        let Ok(terms) = check_pass(&self.key, pass, today()) else { return Response::Refused };
        let bell = Arc::new(Notify::new());
        {
            let mut state = self.state();
            let bells = state.waiting.entry(terms).or_default();
            // The places are common: the oldest wait of this owner goes, its connection may be long dead.
            if bells.len() >= WAITS
                && let Some(oldest) = bells.pop_front()
            {
                oldest.notify_waiters();
            }
            bells.push_back(bell.clone());
        }
        let ours = |other: &Arc<Notify>| Arc::ptr_eq(other, &bell);
        let old = || !self.state().waiting.get(&terms).is_some_and(|all| all.iter().any(ours));
        let end = tokio::time::sleep(Duration::from_secs((*wait).min(MAX_WAIT).into()));
        tokio::pin!(end);
        // The acknowledgement and the closed numbers act once: while we wait, the owner may send
        // another list.
        let mut fresh = true;
        let reply = loop {
            // Subscribe before checking: a letter arriving in between is not lost.
            let woken = bell.notified();
            let reply =
                if std::mem::take(&mut fresh) { self.handle(request) } else { self.first(terms) };
            if reply != Response::Empty || old() {
                break reply;
            }
            tokio::select! {
                () = woken => {}
                () = &mut end => break self.first(terms),
                () = gone(stream) => break reply,
            }
        };
        if let Entry::Occupied(mut all) = self.state().waiting.entry(terms) {
            all.get_mut().retain(|other| !ours(other));
            if all.get().is_empty() {
                all.remove();
            }
        }
        reply
    }

    pub fn handle(&self, request: &Request) -> Response {
        self.answer(request, false)
    }

    /// `carried`: somebody else has brought it, and it may have been on its way for long.
    fn answer(&self, request: &Request, carried: bool) -> Response {
        match request {
            Request::Put { ticket, tok, envelope } => self.put(ticket, tok, envelope),
            Request::Poll { tok, ack, .. } => self.poll(tok, ack),
            Request::Fetch { pass, ack, blocked, born, .. } => {
                let reply = self.fetch(pass, ack, blocked, carried);
                // One that is full says it too, but to its owner only.
                let ours = || check_pass(&self.key, pass, today()).is_ok();
                let anew = *born != [0; 8] && *born != self.born && ours();
                if anew { Response::Born(self.born) } else { reply }
            }
            Request::ChunkPut { ticket, id, index, count, chunk } => {
                self.chunk_put(ticket, id, (*index, *count), chunk)
            }
            Request::ChunkGet { id, index } => {
                let state = self.state();
                let chunk = state.files.get(id).and_then(|f| f.chunks.get(index));
                chunk.map_or(Response::Empty, |c| Response::Record(c.clone()))
            }
            Request::ChunkDrop { id } => {
                self.state().drop_file(id);
                Response::Empty
            }
            Request::StoryPut { ticket, id, index, count, born, chunk } => {
                self.story_put(ticket, id, (*index, *count), born, chunk)
            }
            Request::StoryGet { owner, id, index } => {
                let state = self.state();
                let story = state.stories.get(&(*owner, *id)).filter(|f| f.at.elapsed() <= STORY);
                let chunk = story.and_then(|f| f.chunks.get(index));
                chunk.map_or(Response::Empty, |c| Response::Record(c.clone()))
            }
            Request::StoryDrop { ticket, id } => match self.author(ticket) {
                Some((_, owner)) => {
                    self.state().drop_story(&(owner, *id));
                    Response::Empty
                }
                None => Response::Refused,
            },
            // Channels have no mailbox.
            Request::Mark { .. } | Request::Sealed { .. } => Response::Refused,
        }
    }

    /// The owner of the mailbox in person, by their own ticket.
    fn author(&self, ticket: &Ticket) -> Option<(Who, PassName)> {
        let who = check_ticket(&self.key, ticket, today()).ok().filter(|who| who.1 == OWNER)?;
        Some((who, *ticket.first_chunk()?))
    }

    fn story_put(
        &self,
        ticket: &Ticket,
        id: &ChunkId,
        (index, count): (u16, u16),
        born: &Born,
        chunk: &[u8],
    ) -> Response {
        let Some((who, owner)) = self.author(ticket) else { return Response::Refused };
        if index >= count || chunk.len() != CHUNK {
            return Response::Refused;
        }
        if *born != self.born {
            return Response::Born(self.born);
        }
        let (mut state, name) = (self.state(), (owner, *id));
        if let Some(story) = state.stories.get(&name) {
            if story.count != count {
                return Response::Refused;
            }
        } else {
            // Those that are over must not take the room of a new one.
            state.sweep();
            if !state.holds_story(&who.0, count)
                || !state.take(who, usize::from(count) * CHUNK, self.max_bytes)
            {
                return Response::Refused;
            }
        }
        let new = || File { owner: who, count, chunks: BTreeMap::new(), at: Instant::now() };
        state.stories.entry(name).or_insert_with(new).chunks.insert(index, chunk.to_vec());
        Response::Empty
    }

    fn put(&self, ticket: &Ticket, tok: &Token, envelope: &[u8]) -> Response {
        let Ok(who) = check_ticket(&self.key, ticket, today()) else { return Response::Refused };
        let id = record_id(envelope);
        let mut state = self.state();
        let queue = if who.1 == OWNER {
            state.left.get(tok)
        } else {
            state.accounts.get(&who.0).and_then(|a| a.letters.get(&who.1))
        };
        if queue.is_some_and(|l| l.iter().any(|l| l.id == id)) {
            return Response::Empty;
        }
        if !state.take(who, envelope.len(), self.max_bytes) {
            return Response::Refused;
        }
        let queue = if who.1 == OWNER {
            state.left.entry(*tok).or_default()
        } else {
            state.accounts.entry(who.0).or_default().letters.entry(who.1).or_default()
        };
        queue.push_back(Letter { who, id, data: envelope.to_vec(), at: Instant::now() });
        for bell in state.waiting.get(&who.0).into_iter().flatten() {
            bell.notify_waiters();
        }
        Response::Empty
    }

    fn poll(&self, tok: &Token, ack: &RecordId) -> Response {
        let mut state = self.state();
        let Some(letters) = state.left.get_mut(tok) else { return Response::Empty };
        // The first one is always the acknowledged one: the reader has not seen the others yet.
        let gone = letters.pop_front_if(|l| l.id == *ack);
        let next = letters.front().map(|l| l.data.clone());
        if next.is_none() {
            state.left.remove(tok);
        }
        if let Some(l) = gone {
            state.free(l.who, l.data.len());
        }
        next.map_or(Response::Empty, Response::Record)
    }

    fn fetch(&self, pass: &Pass, ack: &RecordId, blocked: &[u64], carried: bool) -> Response {
        let Ok(terms) = check_pass(&self.key, pass, today()) else { return Response::Refused };
        let mut state = self.state();
        if carried {
            // Whom the owner has closed since then stays closed.
            let mut all = state.accounts.get(&terms).map_or(Vec::new(), |a| a.blocked.clone());
            let new: Vec<u64> = blocked.iter().filter(|w| !all.contains(w)).copied().collect();
            // Nobody may fill our memory with numbers, and no number that is there gives way.
            all.extend(new.into_iter().take((4 * MAX_BLOCKED).saturating_sub(all.len())));
            state.block(terms, &all);
        } else {
            state.block(terms, blocked);
        }
        if let Some(l) = state.accounts.get_mut(&terms).and_then(|a| a.take(ack)) {
            state.free(l.who, l.data.len());
        }
        drop(state);
        self.first(terms)
    }

    fn first(&self, terms: Terms) -> Response {
        let state = self.state();
        let next = state.accounts.get(&terms).and_then(Account::next);
        // While nothing more can be left here the owner has to know: then they look for their letters elsewhere.
        let full = state.room(&terms, self.max_bytes) < ENVELOPE;
        let none = if full { Response::Refused } else { Response::Empty };
        next.map_or(none, |l| Response::Record(l.data.clone()))
    }

    fn chunk_put(
        &self,
        ticket: &Ticket,
        id: &ChunkId,
        (index, count): (u16, u16),
        chunk: &[u8],
    ) -> Response {
        let Ok(who) = check_ticket(&self.key, ticket, today()) else { return Response::Refused };
        if index >= count || chunk.len() != CHUNK {
            return Response::Refused;
        }
        let mut state = self.state();
        if let Some(file) = state.files.get(id) {
            if let Some(known) = file.chunks.get(&index) {
                return if known == chunk { Response::Empty } else { Response::Refused };
            }
            // Two know the name of the file, but only the one who started it takes places in it.
            if file.owner != who || file.count != count {
                return Response::Refused;
            }
        } else if !state.take(who, usize::from(count) * CHUNK, self.max_bytes) {
            return Response::Refused;
        }
        let new = || File { owner: who, count, chunks: BTreeMap::new(), at: Instant::now() };
        state.files.entry(*id).or_insert_with(new).chunks.insert(index, chunk.to_vec());
        Response::Empty
    }
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;
    use crate::link::{ask, open_reply, seal_request};
    use crate::local::Local;
    use crate::net::{State as Ready, onion};
    use crate::pass::{hint, issue, ticket};

    fn key() -> Key {
        Zeroizing::new([9; 32])
    }

    fn terms(megabytes: u32, serial: u64) -> Terms {
        Terms { until: today() + 1, megabytes, serial }
    }

    fn letter(n: u32) -> Vec<u8> {
        n.to_be_bytes().repeat(ENVELOPE / 4)
    }

    fn put(b: &Mailbox, ticket: Ticket, tok: Token, n: u32) -> Response {
        b.handle(&Request::Put { ticket, tok, envelope: letter(n) })
    }

    #[test]
    fn letters_wait_for_the_owner_and_leave_when_acknowledged() {
        let b = Mailbox::new(key(), 64 << 20);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let (anna, boris) = (ticket(&pass, 5).unwrap(), ticket(&pass, 6).unwrap());
        let fetch =
            |ack| b.handle(&Request::Fetch { pass, ack, wait: 0, blocked: vec![], born: [0; 8] });
        assert_eq!(fetch([0; 8]), Response::Empty);
        assert_eq!(put(&b, anna, [0; 32], 1), Response::Empty);
        assert_eq!(put(&b, anna, [0; 32], 1), Response::Empty, "a repeat takes no space");
        assert_eq!(put(&b, boris, [0; 32], 2), Response::Empty);
        assert_eq!(b.load(), (2 * ENVELOPE, 1));
        assert_eq!(fetch([0; 8]), Response::Record(letter(1)));
        assert_eq!(fetch([0; 8]), Response::Record(letter(1)), "not lost without confirmation");
        assert_eq!(fetch([9; 8]), Response::Record(letter(1)), "wrong entry");
        assert_eq!(fetch(record_id(&letter(1))), Response::Record(letter(2)));
        assert_eq!(fetch(record_id(&letter(2))), Response::Empty);
        assert_eq!(b.load(), (0, 0), "nothing remains after reading");
        // Someone else's pass and a forged ticket.
        let other = issue(&Zeroizing::new([1; 32]), terms(1, 1)).unwrap();
        let bad =
            Request::Fetch { pass: other, ack: [0; 8], wait: 0, blocked: vec![], born: [0; 8] };
        assert_eq!(b.handle(&bad), Response::Refused);
        assert_eq!(put(&b, ticket(&other, 5).unwrap(), [0; 32], 3), Response::Refused);
    }

    #[test]
    fn owner_leaves_letters_for_those_who_come_later() {
        let b = Mailbox::new(key(), 64 << 20);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let own = ticket(&pass, OWNER).unwrap();
        assert_eq!(put(&b, own, [7; 32], 1), Response::Empty);
        assert_eq!(put(&b, own, [7; 32], 1), Response::Empty);
        let poll = |tok, ack| b.handle(&Request::Poll { tok, ack, wait: 0 });
        let fetch = Request::Fetch { pass, ack: [0; 8], wait: 0, blocked: vec![], born: [0; 8] };
        assert_eq!(b.handle(&fetch), Response::Empty);
        assert_eq!(poll([8; 32], [0; 8]), Response::Empty);
        assert_eq!(poll([7; 32], [0; 8]), Response::Record(letter(1)));
        assert_eq!(poll([7; 32], record_id(&letter(1))), Response::Empty);
        assert_eq!(b.load(), (0, 0));
    }

    #[test]
    fn nobody_takes_more_than_a_fair_share() {
        let b = Mailbox::new(key(), (1 << 20) + ENVELOPE);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let fill = |ticket| {
            (0..1000).take_while(|n| put(&b, ticket, [1; 32], *n) == Response::Empty).count()
        };
        let greedy = fill(ticket(&pass, 5).unwrap());
        assert_eq!(greedy, (1 << 18) / ENVELOPE, "one writer gets a quarter of the box");
        assert_eq!(put(&b, ticket(&pass, 6).unwrap(), [0; 32], 5000), Response::Empty);
        for writer in [OWNER, 6, 7] {
            fill(ticket(&pass, writer).unwrap());
        }
        assert!(b.load().0 <= 1 << 20, "the whole box is no bigger than what is paid for");
        // And all together cannot take more of the server's memory than was set.
        let second = issue(&key(), terms(1, 2)).unwrap();
        let last = ticket(&second, OWNER).unwrap();
        assert!((0..9).take_while(|n| put(&b, last, [2; 32], *n) == Response::Empty).count() <= 1);
    }

    /// A deleted contact kept their ticket, but the box is closed to them and their pile of letters is gone.
    #[test]
    fn nobody_holds_up_the_others_and_the_unwanted_are_shut_out() {
        let b = Mailbox::new(key(), 64 << 20);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let (loud, quiet) = (ticket(&pass, 5).unwrap(), ticket(&pass, 6).unwrap());
        (0..50).for_each(|n| drop(put(&b, loud, [0; 32], n)));
        put(&b, quiet, [0; 32], 99);
        let fetch = |ack, blocked| match b.handle(&Request::Fetch {
            pass,
            ack,
            wait: 0,
            blocked,
            born: [0; 8],
        }) {
            Response::Record(data) => u32::from_be_bytes(data[..4].try_into().unwrap()),
            _ => u32::MAX,
        };
        let id = |n| record_id(&letter(n));
        assert_eq!(fetch([0; 8], vec![]), 0);
        assert_eq!((fetch(id(0), vec![]), fetch(id(99), vec![])), (99, 1), "in a circle");
        b.handle(&Request::ChunkPut {
            ticket: loud,
            id: [3; 32],
            index: 0,
            count: 1,
            chunk: vec![0; CHUNK],
        });
        assert_eq!(fetch([0; 8], vec![5]), u32::MAX);
        assert_eq!(b.load(), (0, 0), "and its chunks too");
        assert_eq!(put(&b, loud, [0; 32], 7), Response::Refused);
        assert!(
            b.state().accounts.values().all(|a| a.used.is_empty()),
            "a refusal leaves no trace"
        );
        assert_eq!(put(&b, quiet, [0; 32], 8), Response::Empty);
        // This list means nothing for another owner, and one's own list can also be withdrawn.
        let other = issue(&key(), terms(1, 2)).unwrap();
        assert_eq!(put(&b, ticket(&other, 5).unwrap(), [0; 32], 1), Response::Empty);
        assert_eq!(fetch(id(8), vec![]), u32::MAX);
        assert_eq!(put(&b, loud, [0; 32], 7), Response::Empty);
        // What strangers bring may be late and only adds: no number gives way, even when there are too many.
        let most = 4 * MAX_BLOCKED as u64;
        let late = |blocked: std::ops::Range<u64>| {
            let (ack, blocked) = ([0; 8], blocked.collect());
            b.answer(&Request::Fetch { pass, ack, wait: 0, blocked, born: [0; 8] }, true);
            b.state().accounts[&terms(1, 1)].blocked.clone()
        };
        for from in (2..most + 2).step_by(MAX_BLOCKED) {
            late(from..from + MAX_BLOCKED as u64);
        }
        let all: Vec<u64> = (2..most + 2).collect();
        assert_eq!((late(0..0), late(9_000..9_001)), (all.clone(), all));
        assert_eq!(put(&b, loud, [0; 32], 7), Response::Refused);
    }

    /// One box, two hosts, and both know the queue name: each takes their own place.
    #[test]
    fn a_shared_queue_name_does_not_mix_the_accounts() {
        let b = Mailbox::new(key(), 64 << 20);
        let (one, two) = (terms(1, 1), terms(1, 2));
        for (n, who) in [(1, one), (2, two)] {
            let own = ticket(&issue(&key(), who).unwrap(), OWNER).unwrap();
            assert_eq!(put(&b, own, [7; 32], n), Response::Empty);
        }
        assert_eq!(b.load(), (2 * ENVELOPE, 2));
        for n in 1..3 {
            let ack = record_id(&letter(n));
            b.handle(&Request::Poll { tok: [7; 32], ack, wait: 0 });
        }
        assert_eq!(b.load(), (0, 0));
    }

    #[test]
    fn chunks_are_kept_until_the_file_is_whole() {
        let b = Mailbox::new(key(), 64 << 20);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let (anna, boris) = (ticket(&pass, 5).unwrap(), ticket(&pass, 6).unwrap());
        let put = |ticket, index, fill| {
            b.handle(&Request::ChunkPut {
                ticket,
                id: [3; 32],
                index,
                count: 3,
                chunk: vec![fill; CHUNK],
            })
        };
        let get = |index| b.handle(&Request::ChunkGet { id: [3; 32], index });
        assert_eq!(get(0), Response::Empty);
        assert_eq!((put(anna, 0, 1), put(anna, 1, 2)), (Response::Empty, Response::Empty));
        assert_eq!((put(anna, 0, 1), put(anna, 0, 9)), (Response::Empty, Response::Refused));
        assert_eq!(put(boris, 2, 9), Response::Refused, "a stranger does not write to this file");
        assert_eq!(put(anna, 3, 9), Response::Refused, "past the end");
        assert_eq!(b.load().0, 3 * CHUNK, "the room is taken for the whole file");
        assert_eq!(get(0), Response::Record(vec![1; CHUNK]));
        assert_eq!(b.handle(&Request::ChunkDrop { id: [3; 32] }), Response::Empty);
        assert_eq!((get(0), b.load()), (Response::Empty, (0, 0)));
    }

    /// Many begin at once. Whoever was let in can finish: otherwise all of them would stop halfway in a full mailbox.
    #[test]
    fn whoever_has_begun_a_file_can_finish_it() {
        let b = Mailbox::new(key(), 64 << 20);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let put = |writer: u64, index| {
            let (ticket, id) = (ticket(&pass, writer).unwrap(), [writer as u8; 32]);
            let chunk = vec![1; CHUNK];
            b.handle(&Request::ChunkPut { ticket, id, index, count: 15, chunk }) == Response::Empty
        };
        let begun: Vec<_> = (1..10).filter(|writer| put(*writer, 0)).collect();
        assert_eq!(begun, [1, 2, 3, 4]);
        assert!(begun.iter().all(|writer| (1..15).all(|index| put(*writer, index))));
        b.handle(&Request::ChunkDrop { id: [1; 32] });
        assert!(put(5, 0), "there is room again");
    }

    /// Everybody who is shown a story knows its name and its key, but only the author puts it, takes it away and has room
    /// for it.
    #[test]
    fn a_story_belongs_to_its_author() {
        let b = Mailbox::new(key(), 64 << 20);
        let (pass, other) =
            (issue(&key(), terms(1, 1)).unwrap(), issue(&key(), terms(1, 2)).unwrap());
        let own = ticket(&pass, OWNER).unwrap();
        let (id, owner) = ([3; 32], *own.first_chunk().unwrap());
        let put = |ticket, id, index, count| {
            let (born, chunk) = (b.born, vec![1; CHUNK]);
            b.handle(&Request::StoryPut { ticket, id, index, count, born, chunk })
        };
        let get = |index| b.handle(&Request::StoryGet { owner, id, index });
        let drop = |ticket| b.handle(&Request::StoryDrop { ticket, id });
        assert_eq!(put(ticket(&pass, 5).unwrap(), id, 0, 2), Response::Refused, "a reader");
        // Another owner has the name in a mailbox of their own only.
        assert_eq!(put(ticket(&other, OWNER).unwrap(), id, 1, 2), Response::Empty);
        assert_eq!(get(1), Response::Empty);
        assert_eq!(put(own, id, 0, 2), Response::Empty);
        assert_eq!(put(own, id, 0, 2), Response::Empty, "a repeat");
        assert_eq!(
            (put(own, id, 2, 2), put(own, id, 1, 3)),
            (Response::Refused, Response::Refused)
        );
        assert_eq!((get(0), get(1)), (Response::Record(vec![1; CHUNK]), Response::Empty));
        // It is no file, and a file with its name is no story.
        assert_eq!(b.handle(&Request::ChunkGet { id, index: 0 }), Response::Empty);
        b.handle(&Request::ChunkDrop { id });
        assert_eq!(drop(ticket(&pass, 5).unwrap()), Response::Refused);
        assert!(matches!(get(0), Response::Record(_)));
        // Three eighths of a megabyte are 23 chunks.
        assert_eq!(put(own, [4; 32], 0, 22), Response::Refused);
        assert_eq!(put(own, [4; 32], 0, 21), Response::Empty);
        assert_eq!(put(own, [7; 32], 0, 1), Response::Refused);
        assert_eq!(drop(own), Response::Empty);
        assert_eq!((get(0), b.load().0), (Response::Empty, 23 * CHUNK));
        // What was put before a restart is gone, and the rest alone is no story.
        let (born, chunk) = ([9; 8], vec![1; CHUNK]);
        let late = |ticket| Request::StoryPut {
            ticket,
            id,
            index: 1,
            count: 2,
            born,
            chunk: chunk.clone(),
        };
        assert_eq!(b.handle(&late(own)), Response::Born(b.born));
        assert_eq!(b.handle(&late(ticket(&pass, 5).unwrap())), Response::Refused);
        let day = STORY + Duration::from_secs(1);
        let Some(past) = Instant::now().checked_sub(day) else { return };
        assert_eq!(put(own, id, 0, 1), Response::Empty);
        b.state().stories.values_mut().for_each(|f| f.at = past);
        // Over, whether it has been swept away or not, and a new one finds room at once.
        assert_eq!((get(0), put(own, [7; 32], 0, 23)), (Response::Empty, Response::Empty));
        assert_eq!(b.load().0, 23 * CHUNK);
    }

    /// Whoever knows of another start is told about this one and loses nothing by it.
    #[test]
    fn the_owner_learns_of_a_restart() {
        let b = Mailbox::new(key(), 64 << 20);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let fetch =
            |born| b.handle(&Request::Fetch { pass, ack: [0; 8], wait: 0, blocked: vec![], born });
        put(&b, ticket(&pass, 5).unwrap(), [0; 32], 1);
        let Response::Born(born) = fetch([255; 8]) else { panic!() };
        assert_eq!(fetch(born), Response::Record(letter(1)));
        assert_eq!(fetch([0; 8]), Response::Record(letter(1)));
        assert_ne!(Mailbox::new(key(), 1).born, born);
        let other = issue(&Zeroizing::new([1; 32]), terms(1, 1)).unwrap();
        let bad =
            Request::Fetch { pass: other, ack: [0; 8], wait: 0, blocked: vec![], born: [255; 8] };
        assert_eq!(b.handle(&bad), Response::Refused);
    }

    #[test]
    fn the_owner_learns_that_the_mailbox_is_full() {
        let b = Mailbox::new(key(), ENVELOPE);
        let (ours, others) =
            (issue(&key(), terms(1, 1)).unwrap(), issue(&key(), terms(1, 2)).unwrap());
        let fetch = |pass, ack| {
            b.handle(&Request::Fetch { pass, ack, wait: 0, blocked: vec![], born: [0; 8] })
        };
        assert_eq!(fetch(ours, [0; 8]), Response::Empty);
        put(&b, ticket(&others, 5).unwrap(), [0; 32], 1);
        assert_eq!(fetch(ours, [0; 8]), Response::Refused);
        // Full or not, it says that it is another one.
        let anew =
            |pass| Request::Fetch { pass, ack: [0; 8], wait: 0, blocked: vec![], born: [9; 8] };
        assert_eq!(b.handle(&anew(ours)), Response::Born(b.born));
        assert!(matches!(fetch(others, [0; 8]), Response::Record(_)));
        assert_eq!(fetch(others, record_id(&letter(1))), Response::Empty, "there is room again");
        // So is one whose own pass is used up, though the others still have room.
        let b = Mailbox::new(key(), 64 << 20);
        let fetch = |pass| {
            b.handle(&Request::Fetch { pass, ack: [0; 8], wait: 0, blocked: vec![], born: [0; 8] })
        };
        for writer in 1..=SHARE as u64 {
            assert!(b.state().take((terms(1, 1), writer), (1 << 20) / SHARE, 64 << 20));
        }
        assert_eq!((fetch(ours), fetch(others)), (Response::Refused, Response::Empty));
    }

    #[test]
    fn old_records_are_forgotten() {
        let b = Mailbox::new(key(), 64 << 20);
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let anna = ticket(&pass, 5).unwrap();
        put(&b, anna, [0; 32], 1);
        put(&b, ticket(&pass, OWNER).unwrap(), [7; 32], 2);
        b.handle(&Request::ChunkPut {
            ticket: anna,
            id: [3; 32],
            index: 0,
            count: 1,
            chunk: vec![0; CHUNK],
        });
        b.state().sweep();
        assert_eq!(b.load().0, 2 * ENVELOPE + CHUNK);
        let Some(past) = Instant::now().checked_sub(KEEP + Duration::from_secs(1)) else { return };
        {
            let mut state = b.state();
            state.accounts.values_mut().for_each(|a| a.letters.get_mut(&5).unwrap()[0].at = past);
            state.left.values_mut().for_each(|l| l[0].at = past);
            state.files.values_mut().for_each(|f| f.at = past);
            state.sweep();
        }
        assert_eq!(b.load(), (0, 0));
    }

    #[tokio::test]
    async fn waiting_owner_gets_the_letter_at_once() {
        let dir = std::env::temp_dir().join(format!("msgr-mailbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (net, b) = (Net::Local(Local::new(dir.clone())), Mailbox::new(key(), 64 << 20));
        let address = Zeroizing::new([4; 32]);
        let to = onion(&address);
        let running = {
            let (net, b) = (net.clone(), b.clone());
            tokio::spawn(async move { tokio::join!(net.run(), b.serve(&net, &address)) })
        };
        net.state().wait_for(|s| *s == Ready::Ready).await.unwrap();
        let pass = issue(&key(), terms(1, 1)).unwrap();
        let anna = ticket(&pass, 5).unwrap();
        let fetch =
            |wait| Request::Fetch { pass, ack: [0; 8], wait, blocked: vec![], born: [0; 8] };
        while ask(&net, &to, &fetch(0)).await != Ok(Response::Empty) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(ask(&net, &to, &fetch(1)).await, Ok(Response::Empty), "expired");
        // An outsider brings the letter: they see only the address of the box.
        let inner = Request::Put { ticket: anna, tok: [0; 32], envelope: letter(1) };
        let secret = errand_key(&anna).unwrap();
        let (sealed, nonce) = seal_request(&secret, hint(&anna), &inner, now()).unwrap();
        let bring = async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            crate::link::forward(&net, &to, &sealed.encode().unwrap()).await.unwrap()
        };
        let waiting = fetch(60);
        let (got, reply) = tokio::join!(ask(&net, &to, &waiting), bring);
        assert_eq!(got, Ok(Response::Record(letter(1))));
        assert_eq!(open_reply(&secret, &nonce, &reply), Ok(Response::Empty));
        // The carrier brought the same again: the reply is as before, and there is no second letter.
        let frame = sealed.encode().unwrap();
        assert_eq!(crate::link::forward(&net, &to, &frame).await.unwrap(), reply);
        assert_eq!(b.load().0, ENVELOPE);
        // A poll with the old list is still waiting, and the owner has already given this writer the right to write again.
        let boris = ticket(&pass, 6).unwrap();
        let stale = Request::Fetch {
            pass,
            ack: record_id(&letter(1)),
            wait: 1,
            blocked: vec![6],
            born: [0; 8],
        };
        let put = Request::Put { ticket: boris, tok: [0; 32], envelope: letter(2) };
        let later = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            (ask(&net, &to, &fetch(0)).await, ask(&net, &to, &put).await)
        };
        let (got, later) = tokio::join!(ask(&net, &to, &stale), later);
        assert_eq!(later, (Ok(Response::Empty), Ok(Response::Empty)));
        assert_eq!((got, b.load().0), (Ok(Response::Record(letter(2))), ENVELOPE));
        // A carrier brings only now what the owner said before they closed the box to somebody.
        assert_eq!(ask(&net, &to, &stale).await, Ok(Response::Empty));
        let own = ticket(&pass, OWNER).unwrap();
        let (late, _) =
            seal_request(&errand_key(&own).unwrap(), hint(&own), &fetch(0), now()).unwrap();
        crate::link::forward(&net, &to, &late.encode().unwrap()).await.unwrap();
        assert_eq!(ask(&net, &to, &put).await, Ok(Response::Refused));
        assert_eq!(ask(&net, &to, &fetch(0)).await, Ok(Response::Empty));
        let mut junk = sealed.encode().unwrap();
        junk[100] ^= 1;
        assert!(crate::link::forward(&net, &to, &junk).await.is_err());
        let last = Request::Fetch {
            pass,
            ack: record_id(&letter(2)),
            wait: 0,
            blocked: vec![],
            born: [0; 8],
        };
        assert_eq!(ask(&net, &to, &last).await, Ok(Response::Empty));
        // One owner cannot take the places of all the others: the oldest wait gives way at once.
        let all = (0..WAITS + 1).map(|n| {
            let (net, waiting) = (net.clone(), fetch(60));
            async move {
                tokio::time::sleep(Duration::from_millis(20 * n as u64)).await;
                ask(&net, &to, &waiting).await
            }
        });
        let first = futures_util::future::select_all(all.map(Box::pin));
        let first = tokio::time::timeout(Duration::from_secs(5), first);
        let (reply, n, others) = first.await.unwrap();
        assert_eq!((reply, n), (Ok(Response::Empty), 0));
        let next = futures_util::future::select_all(others);
        let next = tokio::time::timeout(Duration::from_millis(500), next).await;
        assert!(next.is_err(), "the others wait on");
        running.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
