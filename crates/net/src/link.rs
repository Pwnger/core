//! §7.2: one request, one stream. The frame and the reply have a fixed size.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use zeroize::Zeroizing;

use crate::crypto::{Key, TAG, expand, open, random, seal, short_hash};
use crate::net::{Net, Onion, Stream, Whose};
use crate::store::{Hint, LARGE, Request, Response, SMALL, TIME};
use crate::{Error, Result};

/// A connection through Tor takes seconds to build, and tens of seconds when there are losses.
const DIAL: Duration = Duration::from_secs(60);
const ANSWER: Duration = Duration::from_secs(60);
/// Someone else's errand does not hold a place for long: the address in it may be made up.
const DIAL_FOREIGN: Duration = Duration::from_secs(30);
/// The one who connects speaks first and at once; a silent one would hold a place for nothing.
const FIRST: Duration = Duration::from_secs(20);
/// A sealed request is carried for up to a day, and the clocks may differ by one more day.
const FRESH: u32 = 2 * 86_400;
/// Sizes of the sealed replies.
pub const REPLY_SMALL: usize = 12 + SMALL + TAG;
pub const REPLY_LARGE: usize = 12 + LARGE + TAG;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The service is not there now: its host is offline.
    Unreachable,
    /// The stream opened but there was no reply: whether the request arrived is unknown.
    Broken,
}

type Answer = std::result::Result<Response, Failure>;

pub async fn dial(net: &Net, to: &Onion, whose: Whose) -> std::result::Result<Stream, Failure> {
    let stream = timeout(DIAL, net.dial(to, whose)).await.map_err(|_| Failure::Unreachable)?;
    stream.map_err(|_| Failure::Unreachable)
}

pub async fn ask(net: &Net, to: &Onion, request: &Request) -> Answer {
    talk(dial(net, to, None).await?, request).await
}

/// How long the answer may take: the other side holds a waiting request for as long as it was asked to.
pub fn patience(request: &Request) -> Duration {
    let wait = match request {
        Request::Poll { wait, .. } | Request::Fetch { wait, .. } => *wait,
        _ => 0,
    };
    ANSWER + Duration::from_secs(wait.into())
}

pub async fn talk(mut stream: Stream, request: &Request) -> Answer {
    let frame = request.encode().map_err(|_| Failure::Broken)?;
    let mut raw = vec![0; request.reply_size()];
    let talk = async {
        stream.write_all(&frame).await?;
        stream.flush().await?;
        stream.read_exact(&mut raw).await
    };
    match timeout(patience(request), talk).await {
        Ok(Ok(_)) => Response::decode(&raw, raw.len()).map_err(|_| Failure::Broken),
        _ => Err(Failure::Broken),
    }
}

/// Carries someone else's sealed request and returns the sealed reply.
pub async fn forward(net: &Net, to: &Onion, frame: &[u8]) -> std::result::Result<Vec<u8>, Failure> {
    let stream = timeout(DIAL_FOREIGN, dial(net, to, None)).await;
    let mut stream = stream.map_err(|_| Failure::Unreachable)??;
    let mut raw = Vec::new();
    let talk = async {
        stream.write_all(frame).await?;
        stream.flush().await?;
        (&mut stream).take((REPLY_LARGE + 1) as u64).read_to_end(&mut raw).await
    };
    // A Tor service closes the stream with an error even after a whole reply: we judge by the size.
    let _ = timeout(ANSWER, talk).await;
    if [REPLY_SMALL, REPLY_LARGE].contains(&raw.len()) { Ok(raw) } else { Err(Failure::Broken) }
}

/// The time in sealed requests, in seconds.
pub fn now() -> u32 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u32::try_from(now.as_secs()).unwrap_or(u32::MAX)
}

/// Seals a request with the key shared with the one who will execute it. Returns also what will open the reply.
pub fn seal_request(
    key: &Key,
    hint: Hint,
    request: &Request,
    now: u32,
) -> Result<(Request, [u8; 12])> {
    let nonce = random()?;
    let plain = [&now.to_be_bytes()[..], &request.encode()?].concat();
    Ok((Request::Sealed { hint, nonce, body: seal(key, nonce, &hint, plain)? }, nonce))
}

/// An expired request does not open: `Once` may have forgotten it already.
pub fn open_request(
    key: &Key,
    hint: &Hint,
    nonce: &[u8; 12],
    body: &[u8],
    now: u32,
) -> Result<Request> {
    let raw = Zeroizing::new(open(key, *nonce, hint, body)?);
    let (at, raw) = raw.split_first_chunk::<TIME>().ok_or(Error::Format)?;
    if now.abs_diff(u32::from_be_bytes(*at)) > FRESH {
        return Err(Error::Format);
    }
    match Request::decode(raw)? {
        Request::Sealed { .. } => Err(Error::Format),
        request => Ok(request),
    }
}

/// What a repeat is recognised by. The nonce alone is not enough: the carrier sees it and could take it with its own request.
pub type Mark = [u8; 16];

pub fn mark(hint: &Hint, nonce: &[u8; 12]) -> Mark {
    short_hash(&[b"msgr/v2/once", hint, nonce])
}

/// Sealed requests already executed. The carrier could bring the same one again and again, and
/// the host of the service would think that the contact is online. Lives in memory.
#[derive(Default)]
pub struct Once(Mutex<Seen>);

#[derive(Default)]
struct Seen {
    /// Replies to the latest requests. For the others it is empty.
    replies: HashMap<Mark, Vec<u8>>,
    order: VecDeque<(Mark, u32)>,
    /// Whose replies are still here.
    kept: VecDeque<Mark>,
}

impl Once {
    const MAX: usize = 100_000;
    const REPLIES: usize = 256;

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` means it was seen already. Otherwise we will recognise a repeat from now on, if this request gets a reply.
    pub fn first(&self, mark: &Mark) -> Option<Turn<'_>> {
        let mut seen = self.seen();
        // The request may come from a clock ahead of ours: we remember twice as long as it is valid.
        let old = |at: u32| now().saturating_sub(at) > 2 * FRESH;
        while let Some((gone, _)) = seen.order.pop_front_if(|(_, at)| old(*at)) {
            seen.replies.remove(&gone);
        }
        if seen.replies.contains_key(mark) {
            return None;
        }
        seen.replies.insert(*mark, Vec::new());
        Some(Turn { once: self, mark: *mark, answered: false })
    }

    /// Several people carry one request: the second one gets the same reply, if it is still here.
    pub fn reply(&self, mark: &Mark) -> Option<Vec<u8>> {
        self.seen().replies.get(mark).filter(|r| !r.is_empty()).cloned()
    }

    fn done(&self, mark: &Mark, reply: &[u8]) {
        let mut seen = self.seen();
        let Some(kept) = seen.replies.get_mut(mark) else { return };
        *kept = reply.to_vec();
        // Only now: one that nobody has answered must not take away the memory of another.
        if seen.order.len() >= Self::MAX
            && let Some((gone, _)) = seen.order.pop_front()
        {
            seen.replies.remove(&gone);
        }
        seen.order.push_back((*mark, now()));
        seen.kept.push_back(*mark);
        if seen.kept.len() > Self::REPLIES
            && let Some(late) = seen.kept.pop_front()
            && let Some(reply) = seen.replies.get_mut(&late)
        {
            *reply = Vec::new();
        }
    }
}

/// A request that is being answered. Without an answer, say when the disk is full, it may come again.
pub struct Turn<'a> {
    once: &'a Once,
    mark: Mark,
    answered: bool,
}

impl Turn<'_> {
    pub fn done(mut self, reply: &[u8]) {
        self.answered = true;
        self.once.done(&self.mark, reply);
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if !self.answered {
            self.once.seen().replies.remove(&self.mark);
        }
    }
}

fn reply_key(key: &Key, nonce: &[u8; 12]) -> Result<Key> {
    expand(&key[..], &[b"msgr/v2/errand/reply", nonce])
}

/// A request may be repeated, and the reply will differ: so every reply has its own random nonce.
pub fn seal_reply(key: &Key, nonce: &[u8; 12], size: usize, r: &Response) -> Result<Vec<u8>> {
    let own = random::<12>()?;
    Ok([&own[..], &seal(&*reply_key(key, nonce)?, own, &[], r.encode(size)?)?].concat())
}

pub fn open_reply(key: &Key, nonce: &[u8; 12], raw: &[u8]) -> Result<Response> {
    let (own, raw) = raw.split_first_chunk().ok_or(Error::Format)?;
    let raw = open(&*reply_key(key, nonce)?, *own, &[], raw)?;
    Response::decode(&raw, raw.len())
}

/// Reads a request. Memory is allocated only for a known kind.
pub async fn read(stream: &mut Stream) -> Result<Request> {
    let read = async {
        let op = stream.read_u8().await.map_err(|_| Error::Format)?;
        let mut raw = Zeroizing::new(vec![0; Request::size(op)?]);
        let (first, rest) = raw.split_first_mut().ok_or(Error::Format)?;
        *first = op;
        stream.read_exact(rest).await.map_err(|_| Error::Format)?;
        Request::decode(&raw)
    };
    timeout(FIRST, read).await.map_err(|_| Error::Format)?
}

pub async fn answer(stream: &mut Stream, raw: &[u8]) -> Result<()> {
    let write = async {
        stream.write_all(raw).await?;
        stream.flush().await?;
        stream.shutdown().await
    };
    timeout(ANSWER, write).await.map_err(|_| Error::Format)?.map_err(|_| Error::Format)
}

/// Waits until the asker closes the stream: there is no point in holding a reply for one who left.
pub async fn gone(stream: &mut Stream) {
    // There is never a second request in a stream: any byte is also the end.
    let _ = stream.read_u8().await;
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;
    use crate::local::Local;
    use crate::net::{State, onion};

    fn network(name: &str) -> (std::path::PathBuf, Net) {
        let dir = std::env::temp_dir().join(format!("msgr-link-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir.clone(), Net::Local(Local::new(dir)))
    }

    #[tokio::test]
    async fn requests_reach_the_service_and_nothing_else_does() {
        let (dir, net) = network("ask");
        let secret = Zeroizing::new([7; 32]);
        let to = onion(&secret);
        let request = Request::ChunkDrop { id: [1; 32] };
        assert_eq!(ask(&net, &to, &request).await, Err(Failure::Unreachable));
        assert_eq!(*net.state().borrow(), State::Off);

        let runner = net.clone();
        let run = tokio::spawn(async move { runner.run().await });
        let mut incoming = net.listen(&secret);
        let serve = tokio::spawn(async move {
            let mut good = incoming.recv().await.unwrap();
            let request = read(&mut good).await.unwrap();
            let raw = Response::Refused.encode(request.reply_size()).unwrap();
            answer(&mut good, &raw).await.unwrap();
            // Garbage instead of a request, and a break without a reply.
            assert_eq!(read(&mut incoming.recv().await.unwrap()).await, Err(Error::Format));
            drop(incoming.recv().await.unwrap());
            // The asker left without waiting: that is seen at once.
            let mut held = incoming.recv().await.unwrap();
            read(&mut held).await.unwrap();
            let left = timeout(Duration::from_millis(50), gone(&mut held)).await;
            assert!(left.is_err(), "still waiting");
        });
        net.state().wait_for(|s| *s == State::Ready).await.unwrap();
        while ask(&net, &to, &request).await != Ok(Response::Refused) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        net.dial(&to, None).await.unwrap().write_all(&[99]).await.unwrap();
        assert_eq!(ask(&net, &to, &request).await, Err(Failure::Broken));
        assert_eq!(ask(&net, &to, &request).await, Err(Failure::Broken));
        serve.await.unwrap();

        std::fs::write(dir.join("cut"), "").unwrap();
        net.state().wait_for(|s| *s == State::Offline).await.unwrap();
        assert_eq!(ask(&net, &to, &request).await, Err(Failure::Unreachable));
        run.abort();
        assert!(run.await.is_err());
        assert_eq!(*net.state().borrow(), State::Off);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sealed_requests_open_only_with_the_right_key() {
        let (key, other) = (Zeroizing::new([1; 32]), Zeroizing::new([2; 32]));
        let inner = Request::ChunkDrop { id: [3; 32] };
        let (sealed, nonce) = seal_request(&key, [4; 48], &inner, 9).unwrap();
        let Request::Sealed { hint, body, .. } = &sealed else { panic!() };
        assert_eq!(open_request(&key, hint, &nonce, body, 9).unwrap(), inner);
        assert!(open_request(&other, hint, &nonce, body, 9).is_err());
        assert!(open_request(&key, &[5; 48], &nonce, body, 9).is_err());
        let (nested, own) = seal_request(&key, *hint, &sealed, 9).unwrap();
        let Request::Sealed { body: nested, .. } = nested else { panic!() };
        assert!(open_request(&key, hint, &own, &nested, 9).is_err(), "nesting is forbidden");
        for (now, good) in [(9 + FRESH, true), (10 + FRESH, false)] {
            assert_eq!(open_request(&key, hint, &nonce, body, now).is_ok(), good, "{now}");
        }
        let reply = seal_reply(&key, &nonce, SMALL, &Response::Empty).unwrap();
        assert_eq!(open_reply(&key, &nonce, &reply), Ok(Response::Empty));
        assert!(open_reply(&other, &nonce, &reply).is_err());
        assert!(open_reply(&key, &[9; 12], &reply).is_err());
        let again = seal_reply(&key, &nonce, SMALL, &Response::Empty).unwrap();
        assert_ne!(reply, again, "a repeated request does not repeat the answer nonce");
    }

    #[test]
    fn a_sealed_request_is_done_once() {
        let (once, nonce) = (Once::default(), |i: usize| {
            let mut out = Mark::default();
            out[..8].copy_from_slice(&(i as u64).to_be_bytes());
            out
        });
        // Nobody has answered it, say the network has gone: it may come again.
        assert!(once.first(&nonce(0)).is_some());
        let turn = once.first(&nonce(0)).unwrap();
        assert!(once.first(&nonce(0)).is_none());
        assert_eq!(once.reply(&nonce(0)), None, "still running");
        turn.done(b"reply");
        assert_eq!(once.reply(&nonce(0)).unwrap(), b"reply");
        for i in 1..=Once::REPLIES {
            assert!(once.reply(&nonce(0)).is_some());
            once.first(&nonce(i)).unwrap().done(b"other");
        }
        assert_eq!(once.reply(&nonce(0)), None, "answers are not remembered for long");
        assert!(once.first(&nonce(0)).is_none(), "and the request itself is remembered longer");
        once.seen().order[0].1 -= 2 * FRESH + 9;
        assert!(
            once.first(&nonce(0)).is_some(),
            "an expired one will not open anyway, no need to remember it"
        );
        for i in 0..Once::MAX {
            once.first(&nonce(1000 + i)).unwrap().done(b"");
        }
        assert!(once.seen().replies.len() <= Once::MAX && once.seen().order.len() <= Once::MAX);
        // The oldest of a full list is known like the others.
        let oldest = once.seen().order[0].0;
        assert!(once.first(&oldest).is_none() && once.seen().order[0].0 == oldest);
        // Not answered, it may come again, and only the second time is remembered.
        drop(once.first(&nonce(7)).unwrap());
        assert!(once.first(&oldest).is_none(), "it has not pushed out another");
        once.first(&nonce(7)).unwrap().done(b"");
        assert!(once.first(&nonce(7)).is_none());
    }
}
