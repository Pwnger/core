//! §7: our own onion service. Contacts bring their letters themselves and take ours.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use msgr_net::link::{Once, answer, gone, mark, now, open_request, read, seal_reply};
use msgr_net::net::{Incoming, Onion, State, Stream};
use msgr_net::store::{Request, Response, Token};
use tokio::sync::Semaphore;
use tokio::task::{AbortHandle, JoinSet};

use crate::client::Client;
use crate::outbox::Taker;
use crate::places::Owner;
use crate::{attachments, channels, echoes, inbox, outbox, stories};

/// We do not keep a stream without an answer longer than this.
const MAX_WAIT: u16 = 600;
const MAX_STREAMS: usize = 512;
/// Long waits of one contact: they take places that all the others need too.
const WAITS: u64 = 4;

/// Keeps all the current addresses open.
pub(crate) async fn run(client: &Arc<Client>) {
    let mut open: HashMap<Onion, AbortHandle> = HashMap::new();
    let mut tasks = JoinSet::new();
    loop {
        // Subscribe before checking: a change between them is not lost.
        let woken = client.wake.notified();
        if let Ok(book) = client.book() {
            open.retain(|at, task| {
                let mut ours = book.own.iter().chain(&book.logs);
                let keep = ours.any(|(_, own)| own == at) && !task.is_finished();
                if !keep {
                    task.abort();
                }
                keep
            });
            for (secret, at) in book.own.iter().chain(&book.logs) {
                if !open.contains_key(at) {
                    let incoming = client.net.listen(secret);
                    open.insert(*at, tasks.spawn(serve(client.clone(), *at, incoming)));
                }
            }
        }
        tokio::select! {
            () = woken => {}
            Some(_) = tasks.join_next() => {}
        }
    }
}

async fn serve(client: Arc<Client>, at: Onion, mut incoming: Incoming) {
    let once = Arc::new(Once::default());
    let places = Arc::new(Semaphore::new(MAX_STREAMS));
    let mut tasks = JoinSet::new();
    while let Some(stream) = incoming.recv().await {
        while tasks.try_join_next().is_some() {}
        // No free places: the stream is closed, the other side retries.
        let Ok(place) = places.clone().try_acquire_owned() else { continue };
        let (client, once, mut state) = (client.clone(), once.clone(), client.net.state());
        if *state.borrow_and_update() != State::Ready {
            continue;
        }
        tasks.spawn(async move {
            let _place = place;
            tokio::select! {
                () = talk(&client, &at, &once, stream) => {}
                // The network is gone: the other side is no longer at that end, though the stream says nothing about it.
                _ = state.changed() => {}
            }
        });
    }
}

async fn talk(client: &Client, at: &Onion, once: &Once, mut stream: Stream) {
    let Ok(request) = read(&mut stream).await else { return };
    let raw = match request {
        Request::Sealed { hint, nonce, body } => {
            let Some(key) = client.find(|b| b.hints.get(&(*at, hint)).cloned()) else { return };
            let Ok(request) = open_request(&key, &hint, &nonce, &body, now()) else { return };
            let mark = mark(&hint, &nonce);
            if let Some(turn) = once.first(&mark) {
                // An errand cannot wait: its answer is carried onward at once.
                let Some(reply) = handle(client, at, &request, None).await else { return };
                let reply = seal_reply(&key, &nonce, request.reply_size(), &reply);
                reply.inspect(|raw| turn.done(raw))
            } else {
                once.reply(&mark).ok_or(msgr_net::Error::Format)
            }
        }
        request => {
            let reply = handle(client, at, &request, Some(&mut stream)).await;
            let Some(reply) = reply else { return };
            reply.encode(request.reply_size())
        }
    };
    if let Ok(raw) = raw {
        let _ = answer(&mut stream, &raw).await;
    }
}

/// `None` hangs up: a refusal would tell the contact that we do not know them, and they would not
/// come back for ten minutes.
async fn handle(
    client: &Client,
    at: &Onion,
    request: &Request,
    stream: Option<&mut Stream>,
) -> Option<Response> {
    client.book().ok()?;
    let owner = |tok: &Token| client.find(|b| b.names.get(&(*at, *tok)).copied());
    // A stranger brought the request: it does not make the contact themselves any easier to reach.
    let carried = stream.is_none();
    Some(match request {
        Request::Put { tok, envelope, .. } => {
            let Some(Owner::Writes(contact)) = owner(tok) else { return Some(Response::Refused) };
            if !carried {
                client.reached(contact);
            }
            match inbox::receive(client, contact, envelope) {
                Ok(inbox::Found::New) => {
                    if !carried {
                        client.known(contact);
                    }
                    Response::Empty
                }
                Ok(inbox::Found::Other) => Response::Empty,
                Ok(inbox::Found::Alien) => Response::Refused,
                // Not saved, the disk may be full: they will repeat it soon.
                Err(_) => return None,
            }
        }
        Request::Poll { tok, ack, wait } => match owner(tok) {
            Some(Owner::Reads(contact)) => {
                outbox::taken(client, contact, ack);
                let _visit = (!carried).then(|| Visit::new(client, contact, *wait > 0));
                let taker = if carried { Taker::Carrier } else { Taker::Poll };
                let next = || outbox::hand(client, contact, taker);
                hold(client, (contact, false), stream, *wait, &next).await
            }
            Some(Owner::Steps(contact)) => {
                // Two people may have come by one link, and reading a step takes it from nobody.
                let step = || outbox::step(client, contact, (at, tok), ack);
                hold(client, (contact, true), stream, *wait, &step).await
            }
            _ => Response::Refused,
        },
        Request::ChunkGet { id, index } => {
            let found = match owner(id) {
                Some(Owner::File(blob)) => attachments::serve(client, blob, *index),
                Some(Owner::Story(story)) => stories::serve(client, story, *index),
                Some(Owner::Log(channel)) => channels::page(client, channel, *index),
                _ => return Some(Response::Refused),
            };
            found.map_or(Response::Empty, Response::Record)
        }
        Request::ChunkPut { id, index, chunk, .. } => {
            let Some(Owner::Wants(blob)) = owner(id) else { return Some(Response::Refused) };
            match attachments::take(client, blob, *index, chunk) {
                Ok(true) => Response::Empty,
                Ok(false) => Response::Refused,
                // As with a letter.
                Err(_) => return None,
            }
        }
        // Whoever carries it for somebody may have the link, and would see what that person thinks of a post.
        Request::Mark { .. } if carried => Response::Refused,
        Request::Mark { id, nonce, body } => {
            let Some(Owner::Log(channel)) = owner(id) else { return Some(Response::Refused) };
            echoes::hear(client, channel, *nonce, body).map_or(Response::Refused, Response::Record)
        }
        // Only a mailbox can do this.
        Request::ChunkDrop { .. }
        | Request::Fetch { .. }
        | Request::Sealed { .. }
        | Request::StoryPut { .. }
        | Request::StoryGet { .. }
        | Request::StoryDrop { .. } => Response::Refused,
    })
}

/// Answers as soon as there is something to give, but no later than `wait` seconds.
/// A new wait of the contact ends the old one, whose connection is probably dead: a letter given to it would be lost
/// for 20 seconds, and as long as it lasts we would not come to them ourselves. For the steps of a handshake there may
/// be `WAITS`: several people may have the same link, and they must not take the place of the contact.
async fn hold(
    client: &Client,
    (contact, steps): (u32, bool),
    stream: Option<&mut Stream>,
    wait: u16,
    next: &(dyn Fn() -> Option<Vec<u8>> + Sync),
) -> Response {
    let wait = if stream.is_some() { wait.min(MAX_WAIT) } else { 0 };
    let most = if steps { WAITS } else { 1 };
    let count = |more: u64| {
        let mut live = client.live();
        let all = live.waits.entry((contact, steps)).or_default();
        *all += more;
        *all
    };
    let turn = if wait > 0 { count(1) } else { 0 };
    if wait > 0 {
        client.wake.notify_waiters();
    }
    let end = tokio::time::sleep(Duration::from_secs(wait.into()));
    let left = async {
        match stream {
            Some(stream) => gone(stream).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(end, left);
    loop {
        let woken = client.wake.notified();
        // The retry time comes by itself, nobody wakes us for it. We look before we take a letter: otherwise a time that passed
        // between these steps would be lost.
        let due = outbox::waiting(client, contact).1.unwrap_or(Duration::MAX);
        let late = || wait > 0 && count(0) >= turn + most;
        if late() {
            return Response::Empty;
        }
        if let Some(envelope) = next() {
            if late() && !steps {
                // A new wait has begun this very moment, and the letter belongs there.
                outbox::taken(client, contact, &[0; 8]);
                client.wake.notify_waiters();
                return Response::Empty;
            }
            return Response::Record(envelope);
        }
        if wait == 0 {
            return Response::Empty;
        }
        tokio::select! {
            () = woken => {}
            () = tokio::time::sleep(due) => {}
            () = &mut end => return Response::Empty,
            () = &mut left => return Response::Empty,
        }
    }
}

/// The contact is with us now: there is no need to call them ourselves.
struct Visit<'a>(&'a Client, u32);

impl<'a> Visit<'a> {
    fn new(client: &'a Client, contact: u32, stays: bool) -> Self {
        client.known(contact);
        client.live().peer(contact).came(stays);
        Self(client, contact)
    }
}

impl Drop for Visit<'_> {
    fn drop(&mut self) {
        self.0.live().peer(self.1).left();
        self.0.wake.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{friends, texts};

    async fn ask(client: &Client, request: Request) -> Response {
        ask_at(client, &client.book().unwrap().main.unwrap(), request).await
    }

    async fn ask_at(client: &Client, at: &Onion, request: Request) -> Response {
        let mut stream: Stream = Box::new(tokio::io::duplex(1).0);
        handle(client, at, &request, Some(&mut stream)).await.unwrap()
    }

    #[tokio::test]
    async fn one_contact_cannot_take_all_the_places() {
        let (_dir, a, _) = friends("waits");
        let (id, _) = a.invite("Вера").unwrap();
        let book = a.book().unwrap();
        let ((at, tok), _) = book.names.iter().find(|(_, o)| **o == Owner::Steps(id)).unwrap();
        let (at, tok) = (*at, *tok);
        // Nothing to give: they all wait.
        let gone = a.live().outbox.extract_if(.., |_, i| i.contact == id).count();
        assert!(gone > 0);
        let mut all = JoinSet::new();
        for n in 0..WAITS + 3 {
            let a = a.clone();
            all.spawn(async move {
                // The other end is alive and silent.
                let (stream, _other) = tokio::io::duplex(1);
                let mut stream: Stream = Box::new(stream);
                let poll = Request::Poll { tok, ack: [0; 8], wait: 600 };
                (n, handle(&a, &at, &poll, Some(&mut stream)).await)
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for _ in 0..3 {
            let done = tokio::time::timeout(Duration::from_secs(5), all.join_next()).await;
            let (n, reply) = done.unwrap().unwrap().unwrap();
            assert!(n < 3 && reply == Some(Response::Empty), "{n}");
        }
        assert!(tokio::time::timeout(Duration::from_millis(200), all.join_next()).await.is_err());
    }

    #[tokio::test]
    async fn a_letter_goes_only_to_the_newest_wait() {
        let (_dir, a, b) = friends("newest");
        let at = a.book().unwrap().main.unwrap();
        let tok = b.book().unwrap().routes[&1].recv[0].token(&at).unwrap();
        let wait = async || {
            let (stream, other) = tokio::io::duplex(1);
            let a = a.clone();
            let poll = Request::Poll { tok, ack: [0; 8], wait: 600 };
            let mut stream: Stream = Box::new(stream);
            let held = tokio::spawn(async move { handle(&a, &at, &poll, Some(&mut stream)).await });
            tokio::time::sleep(Duration::from_millis(20)).await;
            (held, other)
        };
        // The connection of the first one died without a word.
        let (dead, _other) = wait().await;
        let (new, _other) = wait().await;
        assert_eq!(dead.await.unwrap(), Some(Response::Empty));
        a.send_text(1, "привет").unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(5), new).await.unwrap().unwrap();
        assert!(matches!(reply, Some(Response::Record(_))));
    }

    /// Two came by one link: both read the handshake steps, and reading does not destroy them.
    #[tokio::test]
    async fn steps_are_read_by_everyone_with_the_link() {
        let (_dir, a, _) = friends("steps");
        let (id, _) = a.invite("Вера").unwrap();
        let book = a.book().unwrap();
        let (name, _) = book.names.iter().find(|(_, owner)| **owner == Owner::Steps(id)).unwrap();
        let step = |after: &_| outbox::step(&a, id, (&name.0, &name.1), after);
        let first = step(&[0; 8]).unwrap();
        for _ in 0..2 {
            let (mut ack, mut seen) = ([0; 8], 0);
            while let Some(envelope) = step(&ack) {
                assert!(seen > 0 || envelope == first);
                ack = msgr_net::store::record_id(&envelope);
                seen += 1;
            }
            assert_eq!(seen, 4);
        }
        assert_eq!(step(&[9; 8]).unwrap(), first, "the unknown goes first");
    }

    /// The carrier brings the same private poll again: this does not make the contact "online".
    #[tokio::test]
    async fn a_carried_request_works_once() {
        let (_dir, a, b) = friends("replay");
        a.send_text(1, "привет").unwrap();
        let at = a.book().unwrap().main.unwrap();
        let route = b.book().unwrap().routes[&1].clone();
        let to = crate::network::To::person(1, at, route.send.as_ref().unwrap()).unwrap();
        let tok = route.recv[0].token(&at).unwrap();
        let poll = Request::Poll { tok, ack: [0; 8], wait: 300 };
        let (record, nonce) = crate::errand::pack(&to, &poll).unwrap();
        let once = Once::default();
        let bring = async || {
            let (mut near, far) = tokio::io::duplex(64 << 10);
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            near.write_all(&record.data[32..]).await.unwrap();
            let mut reply = Vec::new();
            tokio::join!(talk(&a, &at, &once, Box::new(far)), async {
                near.read_to_end(&mut reply).await.unwrap();
            });
            reply
        };
        let first = bring().await;
        let reply = msgr_net::link::open_reply(&to.key, &nonce, &first).unwrap();
        assert!(matches!(reply, Response::Record(_)));
        a.live().peers.clear();
        assert_eq!(bring().await, first, "the second carrier gets the same answer");
        assert!(!a.live().peer(1).online());
    }

    #[tokio::test]
    async fn strangers_get_nothing_and_friends_only_their_own() {
        let (_dir, a, b) = friends("handle");
        a.send_text(1, "привет").unwrap();
        let tok = |c: &Client| {
            let own = c.db.get::<crate::model::Contact>(&crate::model::contact(1)).unwrap();
            own.unwrap()
        };
        let book = a.book().unwrap();
        let at = book.main.unwrap();
        let stranger = Request::Poll { tok: [9; 32], ack: [0; 8], wait: 9 };
        assert_eq!(ask(&a, stranger).await, Response::Refused);
        // `b` reads its queue at `a` until the letters run out.
        let read = tok(&b).recv.last().unwrap().queue.token(&at).unwrap();
        let mut ack = [0; 8];
        // At our other address this name is foreign: otherwise he would learn that it is ours too.
        let poll = Request::Poll { tok: read, ack, wait: 0 };
        assert_eq!(ask_at(&a, &[9; 32], poll).await, Response::Refused);
        while let Response::Record(envelope) =
            ask(&a, Request::Poll { tok: read, ack, wait: 0 }).await
        {
            inbox::receive(&b, 1, &envelope).unwrap();
            ack = msgr_net::store::record_id(&envelope);
        }
        assert_eq!(texts(&b), ["привет"]);
        assert!(a.live().peer(1).visiting());
        // `b` brings the answer: a foreign envelope is not accepted, its own is accepted twice without harm.
        b.send_text(1, "ответ").unwrap();
        let write = tok(&b).send.unwrap().token(&at).unwrap();
        let put = |envelope| Request::Put { ticket: [0; 48], tok: write, envelope };
        // It is a letter that says that they know us, and not that somebody rings with a token.
        a.send_text(1, "ждёт").unwrap();
        let far = crate::client::now_ms() + 3_600_000;
        let soon = || a.live().outbox.values().all(|i| i.next_ms < far);
        a.live().outbox.values_mut().for_each(|i| i.next_ms = far);
        a.live().peers.remove(&1);
        ask(&a, put(vec![7; msgr_net::store::ENVELOPE])).await;
        assert!(!soon());
        while let Some(envelope) = outbox::hand(&b, 1, Taker::Poll) {
            assert_eq!(ask(&a, put(envelope.clone())).await, Response::Empty);
            assert!(soon());
            assert_eq!(ask(&a, put(envelope)).await, Response::Empty);
        }
        assert_eq!(texts(&a), ["ответ"]);
        assert_eq!(ask(&a, put(vec![7; msgr_net::store::ENVELOPE])).await, Response::Refused);
        // No room on the disk: no answer at all, and the letter is accepted once there is room.
        b.send_text(1, "ещё").unwrap();
        let full = put(outbox::hand(&b, 1, Taker::Poll).unwrap());
        let mut stream: Stream = Box::new(tokio::io::duplex(1).0);
        a.db.unplug();
        assert_eq!(handle(&a, &at, &full, Some(&mut stream)).await, None);
        a.db.plug();
        assert_eq!(ask(&a, full).await, Response::Empty);
        assert_eq!(texts(&a), ["ответ", "ещё"]);
        for other in [
            Request::ChunkGet { id: [1; 32], index: 0 },
            Request::ChunkDrop { id: [1; 32] },
            Request::Fetch { pass: [1; 48], ack: [0; 8], wait: 0, blocked: vec![], born: [0; 8] },
        ] {
            assert_eq!(ask(&a, other).await, Response::Refused);
        }
    }

    /// Whoever carries the words of a reader for them may have the link and would read them.
    #[tokio::test]
    async fn words_about_posts_are_not_taken_from_neighbours() {
        let (_dir, all, own, _) = crate::channels::tests::channel("carried-words");
        let (a, c) = (&all[0], crate::channels::tests::load(&all[0], own));
        let word = echoes::Word { number: 1, once: [1; 8], seen: true, was: 0, now: 0 };
        let body = echoes::seal_words(&c.read, [1; 12], &[word]).unwrap();
        let id = attachments::chunk_id(&c.read, &c.at).unwrap();
        let mark = Request::Mark { id, nonce: [1; 12], body };
        assert_eq!(handle(a, &c.at, &mark, None).await, Some(Response::Refused));
        assert!(matches!(ask_at(a, &c.at, mark).await, Response::Record(_)));
    }
}
