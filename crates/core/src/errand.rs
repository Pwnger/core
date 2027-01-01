//! §11: errands. With no internet of one's own, a person nearby carries out a sealed request, and the answer returns
//! through those who carried the request. Only the author can open the answer.
//! Everything lives in memory: answer keys do not belong on disk, and the author will issue a lost one again.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use msgr_net::crypto::TAG;
use msgr_net::link::{Failure, REPLY_LARGE, REPLY_SMALL, now, open_reply, seal_request};
use msgr_net::store::{LARGE, Request, Response, SEALED, SMALL};
use tokio::sync::{Notify, Semaphore, mpsc};

use crate::network::To;
use crate::offline::{Hash, Record};

/// The small and large requests `service address[32] | sealed request` and the replies to them:
/// `H16(kind | request) | sealed answer`.
pub(crate) const ASK_S: u8 = 4;
pub(crate) const ASK_L: u8 = 5;
pub(crate) const REPLY_S: u8 = 6;
pub(crate) const REPLY_L: u8 = 7;

/// No reply means we issue a new packet: an evil neighbor could have swallowed the previous one.
/// The first time we wait three times longer than usual for this place of the path, after that twice as long.
const REISSUE: Duration = Duration::from_secs(360);
const MIN_REISSUE: Duration = Duration::from_secs(60);
const PACKETS: usize = 3;
/// Through seven people over Bluetooth a reply takes up to a quarter of an hour (`docs/calc/crowd.py`).
const CARRY: Duration = Duration::from_secs(1200);
/// How long we remember that an errand was seen: the reply returns along this trail.
const TRAIL: Duration = Duration::from_secs(3600);
/// A reply we got ourselves may be twice as large as an errand: we take it even beyond this.
const MAX_BYTES: usize = 16 << 20;
/// With all the trails, the list of what was seen must fit into one list of hashes.
const MAX_COUNT: usize = 8192;
/// How many errands and replies pass in one session with a neighbor.
const MAX_SESSION: usize = 1 << 20;
/// Of them new errands: made-up addresses of one neighbor must not keep the one who has internet busy for long. The rest
/// will come next time.
const MAX_ASKS: usize = 64;
/// What one neighbour may still bring during a visit, however many rounds it has.
pub(crate) struct Room {
    bytes: usize,
    asks: usize,
    /// Bytes of letters brought so far.
    pub letters: usize,
}

impl Default for Room {
    fn default() -> Self {
        Self { bytes: MAX_SESSION, asks: MAX_ASKS, letters: 0 }
    }
}

/// The first reply could be garbage, and only the author can check it.
const MAX_REPLIES: usize = 2;
/// How many replies to our own we remember: otherwise a neighbor would hand them over again at every meeting.
const MAX_KNOWN: usize = 16;
const ALIVE: Duration = Duration::from_secs(900);

pub(crate) const fn size(kind: u8) -> Option<usize> {
    match kind {
        ASK_S => Some(32 + SEALED + SMALL + TAG),
        ASK_L => Some(32 + SEALED + LARGE + TAG),
        REPLY_S => Some(16 + REPLY_SMALL),
        REPLY_L => Some(16 + REPLY_LARGE),
        _ => None,
    }
}

type Mailbox = mpsc::Sender<(Hash, Vec<u8>)>;

struct Errand {
    ask: Record,
    /// Done, expired or no longer needed: only the trail is left.
    spent: bool,
    /// For our own, the data is empty: the reply went to the one waiting, the hash is kept so that it is not brought again.
    replies: Vec<(Hash, Record)>,
    given: usize,
    at: Instant,
    /// Until this time a new packet waits for a person who has not seen the previous one.
    fresh: Instant,
    /// For our own: where to hand the reply, and the previous packets of the same request.
    own: Option<(Mailbox, Vec<Hash>)>,
}

impl Errand {
    fn new(ask: Record, own: Option<(Mailbox, Vec<Hash>)>) -> Self {
        let at = Instant::now();
        Self { ask, spent: false, replies: Vec::new(), given: 0, at, fresh: at, own }
    }

    /// Ours, and made since the conversation with this neighbour `began`.
    fn newer(&self, began: Option<Instant>) -> bool {
        self.own.is_some() && began.is_some_and(|began| self.at > began)
    }

    fn bytes(&self) -> usize {
        self.ask.data.len() + self.replies.iter().map(|(_, r)| r.data.len()).sum::<usize>()
    }

    fn spend(&mut self) {
        self.spent = true;
        self.ask.data = Vec::new();
    }
}

pub(crate) struct Errands {
    on: AtomicBool,
    places: Semaphore,
    nearby: AtomicUsize,
    all: Mutex<HashMap<Hash, Errand>>,
    /// When our reply last came through people nearby, and how long the way there and back takes here.
    answered: Mutex<Option<(Instant, Duration)>>,
    /// Our own internet is back.
    online: Notify,
}

impl Default for Errands {
    fn default() -> Self {
        Self {
            on: false.into(),
            places: Semaphore::new(8),
            nearby: 0.into(),
            all: Mutex::default(),
            answered: Mutex::default(),
            online: Notify::new(),
        }
    }
}

/// A request ready for an outsider. Only the service `to` can open it, and only we can open the reply.
pub(crate) fn pack(to: &To, request: &Request) -> msgr_net::Result<(Record, [u8; 12])> {
    let (sealed, nonce) = seal_request(&to.key, to.hint, request, now())?;
    let frame = sealed.encode()?;
    let kind = if frame.len() == SEALED + SMALL + TAG { ASK_S } else { ASK_L };
    Ok((Record { kind, data: [&to.at[..], &frame].concat() }, nonce))
}

/// To how many different people everyone gives an errand: from 2 to 7, more in a crowd. This gets through almost always,
/// and nobody passes it to the whole crowd (`docs/calc/crowd.py`).
fn few(nearby: usize) -> usize {
    (nearby.saturating_add(1).next_power_of_two().ilog2() as usize).clamp(2, 7)
}

impl Errands {
    pub(crate) fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    pub(crate) fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    pub(crate) fn online(&self) {
        self.online.notify_waiters();
    }

    pub(crate) fn set_nearby(&self, count: usize) {
        self.nearby.store(count, Ordering::Relaxed);
    }

    /// How many of our own errands to keep at once: in a crowd the air is shared. A divisor of eight.
    fn window(&self) -> u32 {
        if self.nearby.load(Ordering::Relaxed) < 10 { 8 } else { 2 }
    }

    pub(crate) fn alive(&self) -> bool {
        self.answered().is_some_and(|(at, _)| at.elapsed() < ALIVE)
    }

    fn answered(&self) -> Option<(Instant, Duration)> {
        self.answered.lock().ok().and_then(|a| *a)
    }

    fn learn(
        &self,
        change: impl FnOnce(Option<(Instant, Duration)>) -> Option<(Instant, Duration)>,
    ) {
        if let Ok(mut a) = self.answered.lock() {
            *a = change(*a);
        }
    }

    fn all(&self) -> MutexGuard<'_, HashMap<Hash, Errand>> {
        let mut all = self.all.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        all.retain(|_, e| e.at.elapsed() < TRAIL);
        for e in all.values_mut().filter(|e| !e.spent && e.at.elapsed() > CARRY) {
            e.spend();
        }
        all
    }

    /// Gives the request to people nearby and waits for a reply. If our internet is back, there is no point in waiting.
    pub(crate) async fn ask(
        &self,
        to: &To,
        request: &Request,
        alone: &(dyn Fn() -> bool + Sync),
    ) -> Result<Response, Failure> {
        let _place = self.places.acquire_many(8 / self.window()).await;
        let (tx, mut rx) = mpsc::channel(MAX_KNOWN);
        let mut mine = Mine { errands: self, packets: Vec::new() };
        let mut wait = self.answered().map_or(REISSUE, |(_, way)| way * 3);
        for _ in 0..PACKETS {
            wait = wait.clamp(MIN_REISSUE, REISSUE);
            let (ask, nonce) = pack(to, request).map_err(|_| Failure::Broken)?;
            let (hash, before) = (ask.hash(), mine.packets.iter().map(|(h, ..)| *h).collect());
            let errand = Errand::new(ask, Some((tx.clone(), before)));
            self.all().insert(hash, Errand { fresh: Instant::now() + wait / 6, ..errand });
            mine.packets.push((hash, nonce, Instant::now()));
            let late = tokio::time::sleep(wait);
            wait *= 2;
            tokio::pin!(late);
            loop {
                let online = self.online.notified();
                if !alone() {
                    return Err(Failure::Unreachable);
                }
                tokio::select! {
                    Some((hash, reply)) = rx.recv() => {
                        let Some((_, nonce, sent)) = mine.packets.iter().find(|(h, ..)| *h == hash)
                        else { continue };
                        // It did not open, so it is garbage from a neighbor: the real one may still come.
                        if let Ok(r) = open_reply(&to.key, nonce, &reply) {
                            // One lucky case does not shorten the path: the estimate shrinks no faster than by half.
                            self.learn(|a| {
                                let way = sent.elapsed().max(a.map_or(Duration::ZERO, |(_, w)| w / 2));
                                Some((Instant::now(), way))
                            });
                            return Ok(r);
                        }
                    }
                    () = online => {}
                    () = &mut late => break,
                }
            }
        }
        // The path could have become longer: next time we wait more.
        self.learn(|a| a.map(|(at, _)| (at, REISSUE / 3)));
        Err(Failure::Unreachable)
    }

    /// What we have already seen: the neighbor will not send it, and will give the replies to it.
    /// Of our own only those from before `began`: one that appears right after a letter would tell whose that letter is.
    pub(crate) fn seen(&self, began: Option<Instant>) -> Vec<Hash> {
        let all = self.all();
        all.iter()
            .filter(|(_, e)| !e.newer(began))
            .flat_map(|(h, e)| std::iter::once(*h).chain(e.replies.iter().map(|(h, _)| *h)))
            .collect()
    }

    /// What to give a neighbour who has seen `theirs`. What does not fit into `room` they would refuse.
    pub(crate) fn offer(
        &self,
        theirs: &HashSet<Hash>,
        room: &mut Room,
        began: Option<Instant>,
    ) -> Vec<Record> {
        let few = few(self.nearby.load(Ordering::Relaxed));
        let all = self.all();
        let mut out = Vec::new();
        for (hash, e) in all.iter().filter(|(_, e)| !e.newer(began)) {
            if theirs.contains(hash) {
                // A reply is needed only by the one who carried the errand: along this trail it reaches the author.
                let ready =
                    e.replies.iter().filter(|(h, r)| !r.data.is_empty() && !theirs.contains(h));
                out.extend(ready.map(|(_, r)| (false, r)));
            } else if !e.spent && e.given < few {
                // There is a reply, but we carry it anyway: it may be garbage, and only the author will find out.
                let before = e.own.iter().flat_map(|(_, before)| before);
                if Instant::now() >= e.fresh || !before.into_iter().any(|h| theirs.contains(h)) {
                    out.push((e.own.is_none(), &e.ask));
                }
            }
        }
        // Replies before errands, our own before others', small before large.
        out.sort_by_key(|(foreign, r)| (r.kind < REPLY_S, *foreign, r.data.len()));
        out.retain(|(_, r)| {
            let ask = usize::from(r.kind < REPLY_S);
            let fits = r.data.len() <= room.bytes && ask <= room.asks;
            room.asks -= if fits { ask } else { 0 };
            room.bytes -= if fits { r.data.len() } else { 0 };
            fits
        });
        // But we give without this order: it would show the neighbor which one here is ours.
        out.sort_by_key(|(_, r)| (r.kind < REPLY_S, r.data.len(), r.hash()));
        out.into_iter().map(|(_, r)| r.clone()).collect()
    }

    /// The session succeeded: what was given is counted.
    /// shortcut: sessions running at once do not know about each other and may give to 1-3 more people.
    pub(crate) fn gave(&self, hashes: impl IntoIterator<Item = Hash>) {
        let mut all = self.all();
        for hash in hashes {
            if let Some(e) = all.get_mut(&hash) {
                e.given += 1;
            }
        }
    }

    /// Accepts a neighbor's records. Returns how many replies to us and how many taken to carry.
    pub(crate) fn accept(&self, records: Vec<Record>, room: &mut Room) -> (usize, usize) {
        let mut all = self.all();
        let (mut own, mut carried) = (0, 0);
        let mut used: usize = all.values().map(Errand::bytes).sum();
        for r in records {
            let len = r.data.len();
            if len > room.bytes {
                continue;
            }
            let hash = r.hash();
            let full = used + len > MAX_BYTES;
            if matches!(r.kind, ASK_S | ASK_L) {
                if room.asks > 0 && all.len() < MAX_COUNT && !all.contains_key(&hash) {
                    let mut e = Errand::new(r, None);
                    (room.bytes, room.asks) = (room.bytes - len, room.asks - 1);
                    if full {
                        // Nowhere to carry it, but the trail will show the neighbor that there is no need to ask us again.
                        e.spend();
                    } else {
                        carried += 1;
                        used += len;
                    }
                    all.insert(hash, e);
                }
                continue;
            }
            // There is no point in taking a reply to what we did not carry: otherwise memory would be filled with garbage.
            let Some((of, reply)) = r.data.split_first_chunk::<16>() else { continue };
            let Some(e) = all.get_mut(of) else { continue };
            if e.replies.iter().any(|(h, _)| *h == hash) {
                continue;
            }
            if let Some((mailbox, _)) = &e.own {
                room.bytes -= len;
                // The one waiting cannot keep up with the garbage: the rest will be brought another time.
                if matches!(
                    mailbox.try_send((*of, reply.to_vec())),
                    Err(mpsc::error::TrySendError::Full(_))
                ) {
                    continue;
                }
                own += usize::from(!e.spent);
                if e.replies.len() < MAX_KNOWN {
                    e.replies.push((hash, Record { kind: r.kind, data: Vec::new() }));
                }
            } else if e.replies.len() < MAX_REPLIES && !full {
                e.replies.push((hash, r));
                carried += 1;
                (room.bytes, used) = (room.bytes - len, used + len);
            }
        }
        (own, carried)
    }

    /// Others' errands that someone with internet can carry out.
    pub(crate) fn waiting(&self, count: usize) -> Vec<Record> {
        let all = self.all();
        let ready = all.values().filter(|e| e.own.is_none() && !e.spent);
        let mut ready: Vec<_> = ready.collect();
        ready.sort_by_key(|e| (e.ask.kind, e.at));
        ready.into_iter().take(count).map(|e| e.ask.clone()).collect()
    }

    /// The errand is done. No reply means someone else has already done it or the packet is bad.
    pub(crate) fn done(&self, ask: &Record, reply: Option<&[u8]>) {
        let hash = ask.hash();
        if let Some(e) = self.all().get_mut(&hash) {
            e.spend();
            if let Some(reply) = reply {
                let kind = if reply.len() == REPLY_SMALL { REPLY_S } else { REPLY_L };
                let r = Record { kind, data: [&hash[..], reply].concat() };
                // We trust our own more than others': there could be garbage among them.
                let own = r.hash();
                e.replies.retain(|(hash, _)| *hash != own);
                e.replies.insert(0, (own, r));
                e.replies.truncate(MAX_REPLIES);
            }
        }
    }
}

/// Our own packets of one request: once the waiting is over, there is no point in handing them out anymore.
struct Mine<'a> {
    errands: &'a Errands,
    packets: Vec<(Hash, [u8; 12], Instant)>,
}

impl Drop for Mine<'_> {
    fn drop(&mut self) {
        let mut all = self.errands.all();
        for (hash, ..) in &self.packets {
            if let Some(e) = all.get_mut(hash) {
                e.spend();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use msgr_net::crypto::random;
    use msgr_net::link::{open_request, seal_reply};
    use zeroize::Zeroizing;

    use super::*;
    use crate::envelope::Queue;

    fn ask() -> Record {
        let data = random::<32>().unwrap().repeat(size(ASK_S).unwrap() / 32 + 1);
        Record { kind: ASK_S, data: data[..size(ASK_S).unwrap()].to_vec() }
    }

    fn reply(of: &Record, byte: u8) -> Record {
        let data = [&of.hash()[..], &vec![byte; REPLY_SMALL]].concat();
        Record { kind: REPLY_S, data }
    }

    fn author() -> (Errands, Record, mpsc::Receiver<(Hash, Vec<u8>)>) {
        let (own, record, (tx, rx)) = (Errands::default(), ask(), mpsc::channel(MAX_KNOWN));
        own.all().insert(record.hash(), Errand::new(record.clone(), Some((tx, Vec::new()))));
        (own, record, rx)
    }

    fn meet(a: &Errands, b: &Errands) {
        let (to_b, to_a) = {
            let (a_saw, b_saw) =
                (a.seen(None).into_iter().collect(), b.seen(None).into_iter().collect());
            (
                a.offer(&b_saw, &mut Room::default(), None),
                b.offer(&a_saw, &mut Room::default(), None),
            )
        };
        a.gave(to_b.iter().map(Record::hash));
        b.gave(to_a.iter().map(Record::hash));
        b.accept(to_b, &mut Room::default());
        a.accept(to_a, &mut Room::default());
    }

    /// What appears in the middle of a conversation is not told in it: it would say who has written the letter before it.
    #[test]
    fn ours_waits_for_the_next_conversation() {
        let (own, _, _rx) = author();
        let (before, later) = (Instant::now().checked_sub(Duration::from_secs(9)), Instant::now());
        let told = |began| {
            (own.seen(began).len(), own.offer(&HashSet::new(), &mut Room::default(), began).len())
        };
        assert_eq!((told(before), told(Some(later))), ((0, 0), (1, 1)));
        let carrier = Errands::default();
        carrier.accept(vec![ask()], &mut Room::default());
        assert_eq!(carrier.seen(before).len(), 1, "somebody else's is no secret");
    }

    fn given(e: &Errands) -> usize {
        e.all().values().map(|e| e.given).max().unwrap_or(0)
    }

    #[test]
    fn any_line_of_two_to_seven_people_brings_the_answer_back() {
        for between in 2..=7 {
            let (author, record, mut mailbox) = author();
            let line: Vec<_> = (0..between).map(|_| Errands::default()).collect();
            let row: Vec<_> = [&author].into_iter().chain(&line).collect();
            row.windows(2).for_each(|p| meet(p[0], p[1]));
            let last = line.last().unwrap();
            assert_eq!(last.waiting(9).len(), 1);
            last.done(&record, Some(&vec![9; REPLY_SMALL]));
            assert!(last.waiting(9).is_empty(), "we do not run it twice");
            row.windows(2).rev().for_each(|p| meet(p[0], p[1]));
            assert_eq!(mailbox.try_recv().unwrap(), (record.hash(), vec![9; REPLY_SMALL]));
            let known = author.seen(None).into_iter().collect();
            assert!(
                line[0].offer(&known, &mut Room::default(), None).is_empty(),
                "what was received is not carried again"
            );
        }
    }

    /// A hundred people, one has internet, and nobody gives an errand to more than seven.
    #[test]
    fn crowd_finds_the_only_person_with_internet() {
        assert_eq!([0, 1, 3, 8, 30, 100, 5000].map(few), [2, 2, 2, 4, 5, 7, 7]);
        let (author, record, mut mailbox) = author();
        let mut all = vec![author];
        all.extend((1..100).map(|_| Errands::default()));
        all.iter().for_each(|e| e.set_nearby(99));
        let answered = (0..60).any(|_| {
            for _ in 0..50 {
                let [x, y] = random::<2>().unwrap().map(|b| usize::from(b) % 100);
                if x != y {
                    meet(&all[x], &all[y]);
                }
            }
            if all[99].waiting(1).len() == 1 {
                all[99].done(&record, Some(&vec![9; REPLY_SMALL]));
            }
            mailbox.try_recv().is_ok()
        });
        assert!(answered);
        assert!(all.iter().all(|e| given(e) <= 7));
        assert!(all.iter().any(|e| given(e) >= 2));
    }

    #[test]
    fn junk_neither_fills_memory_nor_goes_further() {
        let (carrier, next, known) = (Errands::default(), Errands::default(), ask());
        assert_eq!(
            carrier.accept(vec![reply(&known, 1)], &mut Room::default()),
            (0, 0),
            "we did not carry this one"
        );
        carrier.accept(vec![known.clone()], &mut Room::default());
        assert_eq!(
            carrier.accept((1..=9).map(|i| reply(&known, i)).collect(), &mut Room::default()),
            (0, MAX_REPLIES)
        );
        assert!(
            carrier.waiting(9).len() == 1
                && carrier.offer(&HashSet::new(), &mut Room::default(), None).len() == 1,
            "stray garbage does not stop an errand"
        );
        // A neighbor who has not seen the errand will not get the reply.
        meet(&carrier, &next);
        assert_eq!(next.seen(None), [known.hash()], "an errand without an answer");
        let flood = || (0..200).map(|_| ask()).collect();
        let (busy, own, _mailbox) = author();
        for _ in 0..9 {
            busy.accept(flood(), &mut Room::default());
        }
        let (none, mut may) = (HashSet::new(), Room::default());
        let out: Vec<_> = busy.offer(&none, &mut may, None).iter().map(Record::hash).collect();
        assert!(
            busy.offer(&none, &mut may, None).is_empty(),
            "the neighbour would refuse the rest"
        );
        assert!(
            out.len() == MAX_ASKS && out.contains(&own.hash()),
            "our own is not lost among others"
        );
        assert!(out.is_sorted(), "and does not give itself away by its place");
        assert!(
            carrier.accept(flood(), &mut Room::default()).1 * size(ASK_S).unwrap() <= MAX_SESSION
        );
        for _ in 0..90 {
            carrier.accept(flood(), &mut Room::default());
        }
        assert!(carrier.all().values().map(Errand::bytes).sum::<usize>() <= MAX_BYTES);
        // However many rounds one visit has, it brings no more than its share.
        let (next, mut visit) = (Errands::default(), Room::default());
        assert_eq!(next.accept(flood(), &mut visit).1, MAX_ASKS);
        assert_eq!(next.accept(flood(), &mut visit).1, 0);
        // There is no memory left, but the neighbor will see that the errand was already given to us.
        let late = ask();
        assert_eq!(carrier.accept(vec![late.clone()], &mut Room::default()), (0, 0));
        assert!(carrier.seen(None).contains(&late.hash()));
        for _ in 0..60 {
            carrier.accept(flood(), &mut Room::default());
        }
        assert!(carrier.all().len() <= MAX_COUNT);
        // Others' stuff has taken all the memory, but that does not concern our own reply, and one we got ourselves pushes out
        // garbage.
        let (tx, mut mailbox) = mpsc::channel(MAX_KNOWN);
        let own = ask();
        carrier.all().insert(own.hash(), Errand::new(own.clone(), Some((tx, Vec::new()))));
        let many = (0..100).map(|i| reply(&own, i)).collect();
        assert_eq!(
            carrier.accept(many, &mut Room::default()),
            (MAX_KNOWN, 0),
            "the rest does not pile up"
        );
        assert!(mailbox.try_recv().is_ok());
        carrier.done(&known, Some(&vec![0xee; REPLY_SMALL]));
        let kept = std::mem::take(&mut carrier.all().get_mut(&known.hash()).unwrap().replies);
        assert_eq!(kept.len(), MAX_REPLIES);
        assert_eq!(kept[0].1.data, reply(&known, 0xee).data);
        assert!(
            carrier
                .offer(&HashSet::new(), &mut Room::default(), None)
                .iter()
                .map(|r| r.data.len())
                .sum::<usize>()
                <= MAX_SESSION
        );
    }

    fn to() -> To {
        To::person(1, [3; 32], &Queue::new(Zeroizing::new([5; 32]))).unwrap()
    }

    /// The service's reply to an errand: it finds the key by the hint.
    fn answer(ask: &Record, response: &Response) -> Vec<u8> {
        let (at, frame) = ask.data.split_at(32);
        assert_eq!(at, to().at);
        let Request::Sealed { hint, nonce, body } = Request::decode(frame).unwrap() else {
            panic!()
        };
        assert_eq!(hint, to().hint);
        let request = open_request(&to().key, &hint, &nonce, &body, now()).unwrap();
        seal_reply(&to().key, &nonce, request.reply_size(), response).unwrap()
    }

    fn poll() -> Request {
        Request::Poll { tok: [0; 32], ack: [0; 8], wait: 0 }
    }

    /// While the errand was waiting, our own internet came back.
    #[tokio::test(start_paused = true)]
    async fn waiting_ends_when_the_internet_is_back() {
        let own = std::sync::Arc::new(Errands::default());
        let alone = std::sync::Arc::new(AtomicBool::new(true));
        let asking = tokio::spawn({
            let (own, alone) = (own.clone(), alone.clone());
            async move { own.ask(&to(), &poll(), &|| alone.load(Ordering::Relaxed)).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        own.online();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!asking.is_finished(), "a false alarm does not stop the waiting");
        alone.store(false, Ordering::Relaxed);
        own.online();
        let began = tokio::time::Instant::now();
        assert_eq!(asking.await.unwrap(), Err(Failure::Unreachable));
        assert!(began.elapsed() < Duration::from_secs(1));
    }

    /// An evil neighbor swallowed the first packet and sent garbage: the reply comes to the second, different packet.
    #[tokio::test(start_paused = true)]
    async fn swallowed_packet_is_replaced_by_a_different_one() {
        let own = std::sync::Arc::new(Errands::default());
        let asking = tokio::spawn({
            let own = own.clone();
            async move { own.ask(&to(), &poll(), &|| true).await }
        });
        let (evil, honest) = (Errands::default(), Errands::default());
        let second = Duration::from_secs(1);
        tokio::time::sleep(second).await;
        meet(&own, &evil);
        let first = evil.waiting(1).pop().unwrap();
        evil.done(&first, Some(&vec![0; REPLY_SMALL]));
        meet(&own, &evil);
        tokio::time::sleep(second).await;
        assert!(!asking.is_finished(), "garbage does not count as an answer");
        tokio::time::sleep(REISSUE).await;
        meet(&own, &evil);
        assert!(evil.waiting(1).is_empty(), "a new packet first waits for another person");
        meet(&own, &honest);
        let second = honest.waiting(9).into_iter().find(|r| r.data != first.data).unwrap();
        honest.done(&second, Some(&answer(&second, &Response::Empty)));
        meet(&own, &honest);
        assert_eq!(asking.await.unwrap(), Ok(Response::Empty));
        assert!(
            own.alive() && own.offer(&HashSet::new(), &mut Room::default(), None).is_empty(),
            "nothing left to hand out"
        );
    }

    /// Nobody answered: after three packets the peer is considered unreachable.
    #[tokio::test(start_paused = true)]
    async fn silence_ends_after_three_packets() {
        let own = Errands::default();
        assert_eq!(own.ask(&to(), &poll(), &|| true).await, Err(Failure::Unreachable));
        assert_eq!(own.all().len(), PACKETS);
        assert!(own.offer(&HashSet::new(), &mut Room::default(), None).is_empty());
    }
}
