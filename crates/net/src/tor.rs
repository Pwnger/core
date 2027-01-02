//! §7.1: the Tor network through `arti`. Its state, the list of relays and the service keys live
//! only in the memory of the process: `patches/arti-in-memory.patch`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arti_client::config::dir::{FallbackDir, FallbackDirBuilder, NetworkConfig};
use arti_client::config::onion_service::OnionServiceConfigBuilder;
use arti_client::config::pt::TransportConfigBuilder;
use arti_client::config::{BoolOrAuto, BridgeConfigBuilder, TorClientConfigBuilder};
use arti_client::status::BlockageKind;
use arti_client::{ErrorKind, HasKind, IsolationToken, StreamPrefs, TorClient, TorClientConfig};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use rustls::client::Resumption;
use rustls::{ClientConfig, RootCertStore};
use safelog::DisplayRedacted;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio_rustls::TlsConnector;
use tor_cell::relaycell::msg::Connected;
use tor_config::{ExplicitOrAuto, PaddingLevel};
use tor_dirmgr::filter::DirFilter;
use tor_geoip::GeoipDb;
use tor_guardmgr::VanguardMode;
use tor_hscrypto::pk::{HsId, HsIdKeypair};
use tor_hsservice::status::State as Health;
use tor_hsservice::{RunningOnionService, StreamRequest, handle_rend_requests};
use tor_linkspec::{HasAddrs, HasRelayIdsLegacy};
use tor_llcrypto::pk::ed25519;
use tor_netdoc::doc::netstatus::{MdRouterStatus, RelayBandwidth};
use tor_netdoc::types::relay_flags::RelayFlag;
use tor_proto::stream::IncomingStreamRequest;

use crate::crypto::{Key, random, short_hash};
use crate::net::{Incoming, Journal, Onion, State, Step, Stream, Whose, note};
use crate::sockets;

type Client = Arc<TorClient<sockets::Runtime>>;

/// The port inside an address: there are no other services on it.
const PORT: u16 = 1;
/// This long without a single step forward and we take it that the network cannot be reached this way, unless bytes keep
/// coming: over a slow link the list of relays takes minutes, and until it is whole there is no step.
const STUCK: Duration = Duration::from_secs(60);
/// Every fifth meeting with a service is silent for more than 8 seconds, sometimes for a minute
/// (45 measurements): after this long we start another one beside it.
const SLOW: Duration = Duration::from_secs(8);
const TRIES: usize = 3;
/// A meeting that goes on this long will hardly work: the relays may still pass our calls to where
/// the other side was before it changed networks. A new one starts from a fresh descriptor.
const MEETING: Duration = Duration::from_secs(35);
/// `arti` closes a circuit this long after its last use, and there is nothing more to join.
const UNUSED: Duration = Duration::from_secs(600);
/// A network that was ready stays silent this long before we build it anew.
const LOST: Duration = Duration::from_secs(300);
/// This long we let services come back by themselves: most often one rendezvous point is lost.
const UNSEEN: Duration = Duration::from_secs(600);
/// The longest pause between two tries: each keeps the radio busy for a minute.
const REST: Duration = Duration::from_secs(600);
const TICK: Duration = Duration::from_secs(5);
/// A live channel to an entry node is not silent this long: in an hour of measurements the longest pause was 14 seconds.
const QUIET: Duration = Duration::from_secs(45);
/// A network that has worked this long counts as sound.
const STEADY: Duration = Duration::from_secs(3600);
/// We take this many failures in a row on nodes that have already worked: the trouble is more likely in the link itself.
const TRUST: u32 = 3;
/// The clock went ahead and the program did not notice: the computer slept.
const SLEPT: Duration = Duration::from_secs(60);
/// Entry nodes: while the first is alive, the others are not needed.
const ENTRIES: usize = 3;
/// All of them may turn out to be closed here: then we take twice as many, but not without end.
const MAX_ENTRIES: usize = 24;
const ENTRY_DAYS: u64 = 120;
/// We remember this many chosen nodes per term.
const KEPT: usize = 60;
const MAX_STREAMS: u32 = 64;
const FIRST_CIRCUIT_MS: i32 = 15_000;
/// `arti` learns from our own circuits how long to wait, and waits for the other side at a meeting
/// 8 times longer. On a quick computer that was down to 1.4 seconds, while a phone on a slow network
/// needs 4 to 14: every try was given up and the contact looked offline. Now it is 33 seconds.
const SHORTEST_CIRCUIT_MS: i32 = 4_000;

/// A two-letter country code.
pub type Country = [u8; 2];

/// Countries whose intelligence services share what they collect: the first five are the "Five Eyes", the first nine
/// the "Nine Eyes", all of them the "Fourteen Eyes".
pub const EYES: [Country; 14] = [
    *b"US", *b"GB", *b"CA", *b"AU", *b"NZ", *b"DK", *b"FR", *b"NL", *b"NO", *b"DE", *b"BE", *b"IT",
    *b"ES", *b"SE",
];

/// The person's settings, the same on all platforms.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    /// Tor bridge lines as bridges.torproject.org gives them.
    pub bridges: Vec<String>,
    /// Do not contact the Tor network itself: the very first packet would give us away to an observer.
    pub only_bridges: bool,
    /// Do not enter through these countries.
    pub avoid_entry: Vec<Country>,
    /// Cover traffic on a phone too, see `covered`.
    pub cover: bool,
}

/// Every few seconds both ends of the connection to the first relay send a cell that means nothing, so the logs of the
/// provider do not show when a letter goes. That keeps the radio of a phone awake, and in published measurements
/// an idle phone spent four times the battery: there it is off unless the person asks. Bridges are for places
/// where the connection itself is watched.
fn covered(rules: &Rules, bridged: bool) -> bool {
    rules.cover || bridged || !cfg!(any(target_os = "android", target_os = "ios"))
}

/// The fingerprint of a node.
type Id = [u8; 20];

/// The entry nodes of this term in the order they were chosen. A node that vanished from the network list for hours
/// returns to its place, and without this memory a new one would replace it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entries {
    term: u64,
    nodes: Vec<Id>,
}

impl std::fmt::Debug for Entries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("…")
    }
}

impl Entries {
    /// The first `count` of the earlier chosen that fit now, and if there are not enough, the next in the row.
    fn choose(&mut self, term: u64, row: &[Id], count: usize) -> Vec<Id> {
        // A clock that went back does not take away the earlier nodes.
        if term > self.term {
            *self = Self { term, nodes: Vec::new() };
        }
        let fit: HashSet<_> = row.iter().collect();
        let mut chosen: Vec<_> =
            self.nodes.iter().filter(|id| fit.contains(id)).take(count).copied().collect();
        for next in row {
            if chosen.len() >= count {
                break;
            }
            if self.nodes.contains(next) {
                continue;
            }
            // A full list does not grow any more, but does not leave us without an entry either.
            if self.nodes.len() < KEPT {
                self.nodes.push(*next);
            }
            chosen.push(*next);
        }
        chosen
    }
}

pub struct Tor {
    dir: Option<PathBuf>,
    /// Entry nodes are chosen from it: even without the memory of them the row is the same after a start.
    seed: Key,
    entries: Arc<watch::Sender<Entries>>,
    rules: watch::Sender<Rules>,
    state: watch::Sender<State>,
    journal: watch::Sender<Journal>,
    again: Notify,
    /// The person is here: the pause between two tries ends, and nothing else changes.
    soon: Notify,
    client: watch::Sender<Option<Client>>,
    doors: Mutex<Vec<Door>>,
    ways: Mutex<HashMap<(u32, Onion), Ways>>,
    /// Since when we have been calling, and not a byte has come from the network.
    /// When the questions were asked that nothing has come after.
    asked: Mutex<Vec<Instant>>,
    changed: Notify,
}

struct Door {
    secret: Key,
    to: mpsc::Sender<Stream>,
}

/// How one session in the network ended.
enum Ended {
    /// Did not get in: worth trying another way.
    Failed,
    /// Worked and went silent.
    Silent,
    /// The services were lost, the bridge program was closed or the computer slept: built again the same way.
    Lost,
    /// Another network or other settings: we start as for the first time.
    New,
}

/// Nobody publishes this service, or none of its relays knows it any more: the person is not there.
fn absent(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::OnionServiceNotFound | ErrorKind::OnionServiceConnectionFailed)
}

/// One circuit to an address of a contact.
struct Way {
    own: IsolationToken,
    born: Instant,
    used: Instant,
    /// When its meeting began, if it has not worked yet.
    began: Option<Instant>,
}

/// The circuits to one address of a contact, the one that worked last goes first. `arti` goes on with
/// a meeting even when nobody waits for it any more, so the next call takes the same ones: it joins
/// that meeting instead of adding one more.
#[derive(Default)]
struct Ways(Vec<Way>);

impl Ways {
    /// A circuit this call has not `tried` yet, and when the meeting on it began. There are never more
    /// than one call may try: a new one appears only when all the others have been tried.
    fn take(&mut self, tried: &[IsolationToken], now: Instant) -> (IsolationToken, Instant) {
        self.0.retain(|way| way.began.is_none_or(|began| now.duration_since(began) < MEETING));
        if let Some(way) = self.0.iter_mut().find(|way| !tried.contains(&way.own)) {
            way.used = now;
            return (way.own, *way.began.get_or_insert(now));
        }
        let own = IsolationToken::new();
        self.0.push(Way { own, born: now, used: now, began: Some(now) });
        (own, now)
    }

    fn ended(&mut self, own: IsolationToken, began: Instant, worked: bool) {
        let Some(at) = self.0.iter().position(|way| way.own == own) else { return };
        if worked {
            let way = self.0.remove(at);
            self.0.insert(0, Way { began: None, ..way });
        } else if self.0.get(at).is_some_and(|way| way.began == Some(began)) {
            // Any other time means that it has worked for somebody since.
            self.0.remove(at);
        }
    }
}

/// Past Tor, as any browser: the person has said so for this file. The site sees the address of the device, and the provider sees
/// which site it is.
pub(crate) async fn straight(host: &str) -> io::Result<Stream> {
    let way = tokio::net::TcpStream::connect((host, 443));
    safe(host, tokio::time::timeout(MEETING, way).await??).await
}

async fn safe(
    host: &str,
    way: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
) -> io::Result<Stream> {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut safe = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    // Nothing that would show the next time that it is us again.
    safe.resumption = Resumption::disabled();
    let name = host.to_owned().try_into().map_err(io::Error::other)?;
    let safe = TlsConnector::from(Arc::new(safe)).connect(name, way);
    Ok(Box::new(tokio::time::timeout(MEETING, safe).await??))
}

impl Tor {
    /// `dir` is a directory that does not survive a power off. It is created when the network starts. With none there
    /// is no network either: we write nothing to the disk. `entries` is what `entries()` returned last time.
    pub fn new(dir: Option<PathBuf>, seed: Key, rules: Rules, entries: Entries) -> Arc<Self> {
        // A second call returns an error: the provider is already chosen.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Arc::new(Self {
            dir,
            seed,
            entries: Arc::new(watch::Sender::new(entries)),
            rules: watch::Sender::new(rules),
            state: watch::Sender::new(State::Off),
            journal: watch::Sender::default(),
            again: Notify::new(),
            soon: Notify::new(),
            client: watch::Sender::default(),
            doors: Mutex::default(),
            ways: Mutex::default(),
            asked: Mutex::default(),
            changed: Notify::new(),
        })
    }

    /// New settings act at once: the network is built anew.
    pub fn set_rules(&self, rules: Rules) {
        self.rules.send_if_modified(|r| std::mem::replace(r, rules.clone()) != rules);
    }

    pub fn state(&self) -> watch::Receiver<State> {
        self.state.subscribe()
    }

    pub fn entries(&self) -> watch::Receiver<Entries> {
        self.entries.subscribe()
    }

    pub fn journal(&self) -> watch::Receiver<Journal> {
        self.journal.subscribe()
    }

    /// The person sees that the connection is stuck before the program does.
    pub fn restart(&self) {
        // Kept if nobody waits at this very moment.
        self.again.notify_one();
    }

    /// The next try need not wait. What is going on now goes on, and the ways are tried in the same order.
    pub fn hasten(&self) {
        // Kept for the end of a try that is going on: whoever writes during it would wait out the whole pause after it.
        // Kept while connected, it would be spent hours later with nobody here. A new network begins without a pause.
        if !matches!(*self.state.borrow(), State::Ready | State::Offline) {
            self.soon.notify_one();
        }
    }

    fn note(&self, step: Step) {
        note(&self.journal, step);
    }

    fn set(&self, state: State) {
        self.state.send_if_modified(|s| std::mem::replace(s, state) != state);
        if state == State::Ready {
            // Asked for before, it has come true.
            let _ = self.soon.notified().now_or_never();
        }
    }

    fn doors(&self) -> MutexGuard<'_, Vec<Door>> {
        self.doors.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn listen(&self, secret: &Key) -> Incoming {
        let (to, incoming) = mpsc::channel(16);
        let mut doors = self.doors();
        // While there is no network nobody else takes the closed ones away.
        doors.retain(|d| !d.to.is_closed());
        doors.push(Door { secret: secret.clone(), to });
        drop(doors);
        self.changed.notify_one();
        incoming
    }

    /// Through an exit, on a circuit of its own. The name of the site is asked for there too.
    pub(crate) async fn site(&self, host: &str) -> io::Result<Stream> {
        let client = self.client.borrow().clone().ok_or(io::ErrorKind::NetworkUnreachable)?;
        let mut prefs = StreamPrefs::new();
        prefs.set_isolation(IsolationToken::new());
        let way = client.connect_with_prefs((host, 443), &prefs);
        safe(host, tokio::time::timeout(MEETING, way).await?.map_err(io::Error::other)?).await
    }

    pub async fn dial(&self, to: &Onion, whose: Whose) -> io::Result<Stream> {
        let client = &self.client.borrow().clone().ok_or(io::ErrorKind::NetworkUnreachable)?;
        let began = Instant::now();
        let mut asked = Vec::new();
        let mut ask = || {
            asked.push(Instant::now());
            self.questions().extend(asked.last());
        };
        ask();
        let host = &HsId::from(*to).display_unredacted().to_string();
        let key = whose.map(|who| (who, *to));
        let mut tried = Vec::new();
        let mut attempt = || {
            let (own, began) = key.map_or_else(
                || (IsolationToken::new(), Instant::now()),
                |key| {
                    let (mut ways, now) = (self.ways(), Instant::now());
                    ways.retain(|_, ways| {
                        ways.0.retain(|way| now.duration_since(way.used) < UNUSED);
                        !ways.0.is_empty()
                    });
                    ways.entry(key).or_default().take(&tried, now)
                },
            );
            tried.push(own);
            async move {
                let mut prefs = StreamPrefs::new();
                prefs.connect_to_onion_services(BoolOrAuto::Explicit(true));
                prefs.set_isolation(own);
                let stream = client.connect_with_prefs((host.as_str(), PORT), &prefs);
                // Whoever joins a meeting has only what is left of its time.
                let stream = tokio::time::timeout_at((began + MEETING).into(), stream).await;
                if let Some(key) = key {
                    let worked = matches!(stream, Ok(Ok(_)));
                    self.ways().entry(key).or_default().ended(own, began, worked);
                }
                stream
                    .map_err(|late| (false, late.into()))?
                    .map_err(|e| (absent(e.kind()), io::Error::other(e)))
            }
        };
        let mut tries = FuturesUnordered::from_iter([attempt()]);
        let mut left = 1..TRIES;
        let mut next = tokio::time::interval_at(tokio::time::Instant::now() + SLOW, SLOW);
        loop {
            tokio::select! {
                Some(done) = tries.next() => match done {
                    Ok(stream) => return Ok(Box::new(stream)),
                    // A broken circuit says nothing about the other side: the next one may work.
                    Err((absent, error)) => match left.next().filter(|_| !absent) {
                        Some(_) => {
                            ask();
                            tries.push(attempt());
                        }
                        None if tries.is_empty() => {
                            if began.elapsed() < TICK {
                                // So quickly only `arti` itself refuses: the network has not been asked.
                                self.questions().retain(|at| !asked.contains(at));
                            }
                            return Err(error);
                        }
                        None => {}
                    },
                },
                _ = next.tick(), if !left.is_empty() => {
                    left.next();
                    ask();
                    tries.push(attempt());
                }
            }
        }
    }

    fn questions(&self) -> MutexGuard<'_, Vec<Instant>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nobody answered a question asked at `asked`: the other side is gone without a word, and the
    /// circuit to it would stay silent for many minutes more.
    pub fn forget(&self, who: u32, to: &Onion, asked: Instant) {
        if let Some(ways) = self.ways().get_mut(&(who, *to)) {
            ways.0.retain(|way| way.born > asked);
        }
    }

    fn ways(&self) -> MutexGuard<'_, HashMap<(u32, Onion), Ways>> {
        self.ways.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn run(&self) {
        struct Off<'a>(&'a Tor);
        impl Drop for Off<'_> {
            fn drop(&mut self) {
                self.0.client.send_replace(None);
                self.0.set(State::Off);
                let _ = self.0.dir.as_ref().map(std::fs::remove_dir_all);
            }
        }
        let _off = Off(self);
        let mut rules = self.rules.subscribe();
        let (mut fails, mut entries, mut patience) = (0, ENTRIES, QUIET);
        // Which of `ways` is next. The one that worked stays.
        let mut way = 0;
        // How many failures to forgive the entry nodes.
        let mut trust = 0;
        loop {
            // The same look for both: with an empty one no change of the network would be noticed later.
            let mut home = own_addresses();
            if home == [None; 2] {
                self.set(State::Offline);
                self.note(Step::Offline);
                while home == [None; 2] {
                    tokio::time::sleep(TICK).await;
                    home = own_addresses();
                }
                // Asked for while there was nothing to start: what begins now is the answer.
                let _ = self.again.notified().now_or_never();
                (way, trust, entries) = (0, 0, ENTRIES);
                (fails, patience) = (0, QUIET);
            }
            let now = {
                let now = rules.borrow_and_update();
                // Changed at the very moment the pause ended for another reason.
                if now.has_changed() {
                    (way, trust, entries) = (0, 0, ENTRIES);
                    (fails, patience) = (0, QUIET);
                }
                now.clone()
            };
            let mut ways = ways(&now);
            if ways.is_empty() {
                // There are no bridges, and going directly is forbidden: better no connection than giving ourselves away.
                self.set(State::Blocked);
                tokio::select! {
                    _ = rules.changed() => {}
                    // The program that hides the bridges may have been installed since, and nobody tells us.
                    () = tokio::time::sleep(REST) => {}
                    () = self.again.notified() => {}
                    () = self.soon.notified() => {}
                    () = rerouted(home) => {}
                    () = unplugged(online) => {}
                }
                continue;
            }
            let bridges = ways.swap_remove(way % ways.len());
            let bridged = !bridges.is_empty();
            let began = Instant::now();
            // Whoever asked for a try has it now. What is asked for from here on holds for the pause after it.
            let _ = self.soon.notified().now_or_never();
            self.set(State::Starting(0));
            self.note(if bridged && bridges != now.bridges {
                Step::BuiltIn
            } else {
                Step::Search(bridges.len())
            });
            let choice =
                Choice::new(&now, (!bridged).then_some(entries), &self.seed, &self.entries);
            let ended = tokio::select! {
                // An error here means the directory or the settings: retry with a pause, as without a network.
                ended = self.session(&now, &bridges, &choice, patience, home) => {
                    ended.unwrap_or(Ended::Failed)
                }
                () = unplugged(online) => Ended::New,
                _ = rules.changed() => self.asked(),
                () = self.again.notified() => self.asked(),
            };
            // The network may have changed just before the end, and what failed there says nothing about this one.
            let ended = match ended {
                Ended::Failed if moved(&home, &own_addresses()) => self.moved(),
                // Nor does it without any network: the loop begins with a look at it.
                Ended::Failed if own_addresses() == [None; 2] => Ended::New,
                ended => ended,
            };
            let ready = self.client.send_replace(None).is_some();
            if ready && !bridged {
                trust = TRUST;
            }
            match ended {
                Ended::Failed => self.note(Step::Failed),
                Ended::Silent => self.note(Step::Silent),
                Ended::Lost => self.note(Step::Lost),
                Ended::New => {}
            }
            match ended {
                Ended::New | Ended::Lost => {
                    if matches!(ended, Ended::New) {
                        (way, trust, entries) = (0, 0, ENTRIES);
                    }
                    (fails, patience) = (0, QUIET);
                    continue;
                }
                // The silence may have meant nothing if the nodes stopped sending padding. Without
                // the delay all clients would build the network anew every minute.
                Ended::Silent if began.elapsed() < STEADY => {
                    // It comes up again and again, and each time nobody answers however long we wait: somebody on the way
                    // may let us only begin.
                    way += usize::from(patience >= LOST);
                    patience = (patience * 2).min(LOST);
                }
                Ended::Silent => patience = QUIET,
                Ended::Failed => {}
            }
            if ready {
                fails = if began.elapsed() > STUCK { 0 } else { fails };
            }
            // One that comes up and never works is no better than one that does not come up.
            if !ready || matches!(ended, Ended::Failed) && began.elapsed() < LOST * 2 {
                way += 1;
            }
            // The list of nodes arrived and nothing moved after that: the entry nodes themselves are closed. Without
            // internet the list would not arrive either, and there would be no reason to open extra nodes.
            let closed = choice.seen.load(Ordering::Relaxed) && online() && !bridged && !ready;
            if closed && trust == 0 {
                entries = (entries * 2).min(MAX_ENTRIES);
            }
            trust = trust.saturating_sub(closed.into());
            fails += 1;
            self.set(State::Blocked);
            // Asked for already, the next try begins at once, and nobody would see that this one has failed: letters go through
            // people nearby only after that.
            tokio::time::sleep(Duration::from_millis(50)).await;
            // Whoever opens the app, writes or goes to another network does not wait for the end of it.
            let pause = Duration::from_secs(5 << fails.min(7)).min(REST);
            let over = async {
                let _ = tokio::time::timeout(pause, self.soon.notified()).await;
            };
            tokio::select! {
                () = over => {
                    // Between two looks.
                    if !moved(&home, &own_addresses()) {
                        continue;
                    }
                    self.moved()
                }
                () = rerouted(home) => self.moved(),
                () = unplugged(online) => Ended::New,
                _ = rules.changed() => self.asked(),
                () = self.again.notified() => self.asked(),
            };
            // Another network or other settings: what failed before says nothing about them.
            (way, trust, entries) = (0, 0, ENTRIES);
            (fails, patience) = (0, QUIET);
        }
    }
}

impl Drop for Tor {
    /// It may never have run.
    fn drop(&mut self) {
        let _ = self.dir.as_ref().map(std::fs::remove_dir_all);
    }
}

impl Tor {
    fn asked(&self) -> Ended {
        self.note(Step::Asked);
        Ended::New
    }

    fn moved(&self) -> Ended {
        self.note(Step::Moved);
        Ended::New
    }
}

/// We reduce `arti` errors to one kind: the details could name addresses and nodes.
fn broken<E>(_: E) -> io::Error {
    io::ErrorKind::Other.into()
}

impl Tor {
    async fn session(
        &self,
        rules: &Rules,
        bridges: &[String],
        choice: &Arc<Choice>,
        patience: Duration,
        home: [Option<IpAddr>; 2],
    ) -> io::Result<Ended> {
        // Every session uses a new directory: an earlier `arti` client does not disappear at once and holds the lock.
        let name = random::<8>().map_err(broken)?.map(|b| format!("{b:02x}")).concat();
        let common = self.dir.as_ref().ok_or(io::ErrorKind::NotFound)?;
        // Held before anything is put there: another process may be clearing up right now.
        let _held = held(common)?;
        // Windows removes nothing that is still open, and the former client lets go of its files only after its session.
        // What `arti` remembers of a directory goes away with it.
        std::fs::read_dir(common)?
            .flatten()
            .for_each(|old| _ = std::fs::remove_dir_all(old.path()));
        let dir = Temporary::new(common.join(name))?;
        let (mut disguises, mut bridges) = (Vec::new(), bridges.to_vec());
        let bridged = !bridges.is_empty();
        if let Some(inside) = INSIDE.get() {
            let names: BTreeSet<&str> = bridges.iter().filter_map(|l| transport(l)).collect();
            if !names.is_empty() {
                disguises.push(Disguise::inside(*inside, &names.into_iter().collect::<Vec<_>>()));
            }
        } else {
            for (names, program) in transports(&bridges) {
                disguises.extend(Disguise::start(&names, &program, &dir.0).await);
            }
        }
        // The other bridges do not need a program that is not here or has not started.
        let all = bridges.len();
        let runs = |name: &str| disguises.iter().any(|d| d.methods.iter().any(|(n, _)| n == name));
        bridges.retain(|l| transport(l).is_none_or(runs));
        if bridges.len() < all {
            self.note(Step::NoDisguise);
        }
        if bridged && bridges.is_empty() {
            // Never directly instead.
            return Err(io::ErrorKind::NotFound.into());
        }
        let bridges = &bridges[..];
        let plain = bridges.iter().any(|l| transport(l).is_none());
        let config = settings(&dir.0, rules, bridges, &disguises).map_err(broken)?;
        // When the session ends, all its connections are cut, whoever holds them.
        let (_alive, runtime) = sockets::runtime()?;
        let builder = TorClient::with_runtime(runtime).config(config);
        let builder = builder.dirfilter(choice.clone() as Arc<dyn DirFilter>);
        let client = builder.create_unbootstrapped_async().await.map_err(broken)?;
        let ready = tokio::select! {
            ready = self.bootstrap(&client) => ready,
            () = rerouted(home) => return Ok(self.moved()),
            () = gone(&mut disguises, plain, Instant::now()) => {
                self.note(Step::NoDisguise);
                false
            }
        };
        if !ready {
            return Ok(Ended::Failed);
        }
        // For the new client these are only names, and nothing is going on under them.
        self.ways().clear();
        self.questions().clear();
        self.client.send_replace(Some(client.clone()));
        self.set(State::Ready);
        self.note(Step::Ready);
        let since = Instant::now();
        tokio::select! {
            ended = self.serve(&client, patience, covered(rules, bridged), home) => ended,
            // Android may close the bridge program, and without it the network is silent.
            () = gone(&mut disguises, plain, since) => {
                self.note(Step::NoDisguise);
                if since.elapsed() >= STUCK {
                    return Ok(Ended::Lost);
                }
                // As if it had never worked: after a pause the next way gets its turn.
                self.client.send_replace(None);
                Ok(Ended::Failed)
            }
        }
    }

    /// Waits for readiness while things move.
    async fn bootstrap(&self, client: &Client) -> bool {
        let mut events = client.bootstrap_events();
        let ready = client.bootstrap();
        tokio::pin!(ready);
        let mut best = 0;
        let mut moved = tokio::time::Instant::now();
        let mut next = moved + STUCK;
        loop {
            tokio::select! {
                done = &mut ready => return done.is_ok(),
                Some(status) = events.next() => {
                    let percent = (status.as_frac() * 100.0) as u8;
                    self.note(match status.blocked().map(|b| b.kind()) {
                        Some(BlockageKind::Offline) => Step::Offline,
                        Some(BlockageKind::Filtering) => Step::Filtered,
                        Some(BlockageKind::ClockSkewed) => Step::Clock,
                        _ => Step::Progress(percent, status.to_string()),
                    });
                    if percent > best {
                        (best, moved) = (percent, tokio::time::Instant::now());
                        next = moved + STUCK;
                        self.set(State::Starting(best));
                    }
                }
                () = tokio::time::sleep_until(next) => {
                    if stuck(moved.elapsed(), tor_proto::time_since_last_incoming_traffic()) {
                        return false;
                    }
                    next += TICK;
                }
            }
        }
    }

    /// Holds the services while the network is alive. `patience` is how much silence to bear, `home` the addresses it was built
    /// from: at this moment there may be none.
    async fn serve(
        &self,
        client: &Client,
        patience: Duration,
        covered: bool,
        home: [Option<IpAddr>; 2],
    ) -> io::Result<Ended> {
        // Each with the last time it could be found.
        let mut services: Vec<(mpsc::Sender<Stream>, Arc<RunningOnionService>, Instant)> =
            Vec::new();
        let mut streams = JoinSet::new();
        let mut tick = tokio::time::interval(TICK);
        let mut clock = Clock::new();
        let mut routed = Instant::now();
        let mut healthy = Instant::now();
        let (mut home, mut six) = (home, Six::default());
        // The last time anybody could find any of our services, or we had none.
        let mut found = Instant::now();
        loop {
            // Services whose hosts are gone close together with the last reference.
            {
                let mut doors = self.doors();
                doors.retain(|d| !d.to.is_closed());
                services.retain(|(to, ..)| !to.is_closed());
                let mut refused = None;
                for door in doors.iter() {
                    if services.iter().all(|(to, ..)| !to.same_channel(&door.to)) {
                        match launch(client, door, &mut streams) {
                            Ok(service) => {
                                services.push((door.to.clone(), service, Instant::now()));
                            }
                            // No reason to cut off the others: it is tried again at the next look.
                            Err(why) => refused = Some(why),
                        }
                    }
                }
                if let Some(why) = refused.filter(|_| services.is_empty()) {
                    return Err(why);
                }
            }
            tokio::select! {
                () = self.changed.notified() => {}
                Some(_) = streams.join_next() => {}
                _ = tick.tick() => {
                    // The network changed: the earlier connections are dead, though nobody knows it yet.
                    let now = own_addresses();
                    if moved(&home, &now) {
                        return Ok(self.moved());
                    }
                    if home[0].is_some() && now[0] == home[0] {
                        // IPv6 changes by itself, and later its new address must not look like a new network. Nor must
                        // the old one that was away for a moment.
                        home[1] = six.look(home[1], now[1]);
                    }
                    if clock.jumped() {
                        return Ok(Ended::Lost);
                    }
                    // A cable pulled for a minute does not break connections: we wait until it is back.
                    let cut = now == [None; 2] && home != now;
                    if cut {
                        routed = Instant::now();
                    }
                    let quiet = tor_proto::time_since_last_incoming_traffic().unwrap_or_default();
                    // Without cover traffic silence says something only after a question. When nobody asks, a dead
                    // connection is noticed by the system: see `sockets::watched`.
                    let mute = unanswered(&mut self.questions(), quiet);
                    let mute = if covered { quiet } else { mute };
                    if mute.min(routed.elapsed()) > patience {
                        return Ok(Ended::Silent);
                    }
                    // `arti` complains because of one foreign node too, while cells keep coming meanwhile.
                    let flows = quiet < TICK * 3 || client.bootstrap_status().blocked().is_none();
                    if flows && !cut {
                        healthy = Instant::now();
                        self.set(State::Ready);
                    } else if healthy.elapsed() > TICK * 3 {
                        self.set(State::Blocked);
                    }
                    if healthy.elapsed() > LOST {
                        return Ok(Ended::Failed);
                    }
                    // There is a network, but nobody can find our services.
                    for (_, service, seen) in &mut services {
                        if !hidden(service.status().state()) {
                            *seen = Instant::now();
                        }
                    }
                    let here = |state| !hidden(state);
                    if services.is_empty() || services.iter().any(|(_, s, _)| here(s.status().state())) {
                        found = Instant::now();
                    }
                    if found.elapsed() > UNSEEN {
                        return Ok(Ended::Lost);
                    }
                    // One of them is no reason to cut everybody off: it is launched anew above.
                    services.retain(|(.., seen)| seen.elapsed() <= UNSEEN);
                }
            }
        }
    }
}

/// How long the oldest of the questions has had no answer, if the last byte came `quiet` ago.
fn unanswered(asked: &mut Vec<Instant>, quiet: Duration) -> Duration {
    asked.retain(|at| at.elapsed() <= quiet);
    asked.iter().map(Instant::elapsed).max().unwrap_or_default()
}

/// `DegradedReachable` is not here: some of the stores have not taken the descriptor, but others have.
fn hidden(state: Health) -> bool {
    !matches!(state, Health::Running | Health::DegradedReachable)
}

fn launch(
    client: &Client,
    door: &Door,
    streams: &mut JoinSet<()>,
) -> io::Result<Arc<RunningOnionService>> {
    // The name is new every time: an earlier service with the same address may not have closed yet.
    let name = random::<8>().map_err(broken)?.map(|b| format!("{b:02x}")).concat();
    let config = OnionServiceConfigBuilder::default()
        .nickname(format!("s{name}").parse().map_err(broken)?)
        .max_concurrent_streams_per_circuit(MAX_STREAMS)
        .build()
        .map_err(broken)?;
    let pair = ed25519::Keypair::from_bytes(&door.secret);
    let key = HsIdKeypair::from(ed25519::ExpandedKeypair::from(&pair));
    let launched = client.launch_onion_service_with_hsid(config, key).map_err(broken)?;
    let (service, requests) = launched.ok_or(io::ErrorKind::Other)?;
    let to = door.to.clone();
    streams.spawn(async move {
        let mut requests = Box::pin(handle_rend_requests(requests));
        // Closed for good, it also lets go of those who are still connected: `arti` would leave them on the line.
        while let Some(request) = tokio::select! {
            request = requests.next() => request,
            () = to.closed() => None,
        } {
            let to = to.clone();
            tokio::spawn(accept(request, to));
        }
    });
    Ok(service)
}

async fn accept(request: StreamRequest, to: mpsc::Sender<Stream>) {
    let ours = matches!(
        request.request(),
        IncomingStreamRequest::Begin(begin) if begin.port().get() == PORT
    );
    if !ours {
        let _ = request.shutdown_circuit();
        return;
    }
    if let Ok(stream) = request.accept(Connected::new_empty()).await {
        // The host does not keep up with the incoming ones: the other side will try again.
        let _ = to.try_send(Box::new(stream));
    }
}

/// The addresses this machine goes out from over IPv4 and IPv6. Not a single packet leaves in doing so.
fn own_addresses() -> [Option<IpAddr>; 2] {
    let from = |own: IpAddr, to: IpAddr| {
        let socket = std::net::UdpSocket::bind((own, 0)).ok()?;
        socket.connect((to, 9)).ok()?;
        socket.local_addr().ok().map(|at| at.ip())
    };
    // Two: somebody may have closed the way to one of them on this very machine.
    let v4 = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(9, 9, 9, 9)];
    let v6 = [
        Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111),
        Ipv6Addr::new(0x2620, 0xfe, 0, 0, 0, 0, 0, 0xfe),
    ];
    [
        v4.into_iter().find_map(|to| from(Ipv4Addr::UNSPECIFIED.into(), to.into())),
        v6.into_iter().find_map(|to| from(Ipv6Addr::UNSPECIFIED.into(), to.into())),
    ]
}

/// Whether there is any network to leave by.
/// shortcut: a machine without a default route counts as offline even if a bridge stands in its own
/// network; ask for the route to the bridges themselves if anybody needs that.
fn online() -> bool {
    own_addresses().iter().any(Option::is_some)
}

/// Returns when the network has been away for three looks in a row: a phone that goes from one
/// Wi-Fi point to another loses it for a moment, and that is no reason to build everything again.
async fn unplugged(online: impl Fn() -> bool) {
    let mut away = 0;
    while away < 3 {
        tokio::time::sleep(TICK).await;
        away = if online() { 0 } else { away + 1 };
    }
}

/// The address we went out by is gone, and there is another one instead.
fn moved(home: &[Option<IpAddr>; 2], now: &[Option<IpAddr>; 2]) -> bool {
    let main = home.iter().find(|at| at.is_some());
    main.is_some_and(|at| !now.contains(at)) && arrived(home, now)
}

/// There is an address that was not there a moment ago. IPv6 changes its own once a day by itself, so we look at it
/// only without IPv4.
fn arrived(last: &[Option<IpAddr>; 2], now: &[Option<IpAddr>; 2]) -> bool {
    let main = last.iter().zip(now).find(|(_, now)| now.is_some());
    main.is_some_and(|(last, now)| now != last)
}

/// Waits until the connection comes back, the network changes or the device wakes up: whatever we waited for before
/// that is long dead. The same address back after one missed look is the same network: starting over each time would
/// never let us finish where Wi-Fi blinks. `home` — the addresses all of it was begun from.
async fn rerouted(home: [Option<IpAddr>; 2]) {
    changed(home, own_addresses, TICK).await;
}

async fn changed(
    mut last: [Option<IpAddr>; 2],
    mut look: impl FnMut() -> [Option<IpAddr>; 2],
    tick: Duration,
) {
    let (mut gone, mut half, mut six) = (0, false, Six::default());
    let mut clock = Clock::new();
    loop {
        tokio::time::sleep(tick).await;
        if clock.jumped() {
            return;
        }
        let now = look();
        if now == [None, None] {
            gone += 1;
            continue;
        }
        if gone > 1 || arrived(&last, &now) {
            return;
        }
        // IPv4 may blink alone, while IPv6 stays.
        half = !half && last[0].is_some() && now[0].is_none();
        if !half {
            // While IPv4 is the same, IPv6 may be away for a moment, and its return is no news.
            let same = now[0].is_some() && now[0] == last[0];
            last = [now[0], six.look(last[1].filter(|_| same), now[1])];
        }
        gone = 0;
    }
}

/// Whether IPv6 was away at the last look.
#[derive(Default)]
struct Six(bool);

impl Six {
    /// The address to remember. The one that is away is kept for one look: if it stays away and comes back when IPv4 is
    /// gone, that is another way out, not the same one.
    fn look(&mut self, last: Option<IpAddr>, now: Option<IpAddr>) -> Option<IpAddr> {
        let away = std::mem::replace(&mut self.0, now.is_none());
        now.or(last.filter(|_| !away))
    }
}

fn days() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / 86_400
}

/// Notices sleep: the wall clock went ahead, and the clock that stands still during sleep did not.
struct Clock(SystemTime, Instant);

impl Clock {
    fn new() -> Self {
        Self(SystemTime::now(), Instant::now())
    }

    fn jumped(&mut self) -> bool {
        let Self(wall, steady) = std::mem::replace(self, Self::new());
        self.0.duration_since(wall).is_ok_and(|w| w > self.1.duration_since(steady) + SLEPT)
    }
}

struct Temporary(PathBuf);

/// Makes a directory that nobody else can look into.
fn private(dir: &Path) -> io::Result<()> {
    let mut make = std::fs::DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.create(dir)
}

/// Makes a common directory and holds it, so that nobody clears it away. `None` — it cannot be locked here.
fn held(dir: &Path) -> io::Result<Option<File>> {
    loop {
        private(dir)?;
        // The place is common, and what stands there may be somebody else's: we clear nothing behind a link.
        if std::fs::symlink_metadata(dir).is_ok_and(|found| !found.is_dir()) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let open = File::open(dir).and_then(|open| open.lock_shared().map(|()| open)).ok();
        // Another process may have removed it before the lock was ours: then we would hold a directory that is gone.
        if dir.exists() && open.as_ref().is_none_or(|open| same(open, dir)) {
            return Ok(open);
        }
    }
}

/// Whether what is at `dir` now is what was opened there.
fn same(open: &File, dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = |of: std::fs::Metadata| (of.dev(), of.ino());
        open.metadata().ok().map(id) == std::fs::metadata(dir).ok().map(id)
    }
    #[cfg(not(unix))]
    {
        let _ = open;
        dir.exists()
    }
}

impl Temporary {
    fn new(dir: PathBuf) -> io::Result<Self> {
        private(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        tor_persist::sweep();
        tor_dirmgr::sweep();
    }
}

/// Is it time to try another way: no step for `still`, no bytes for `quiet`.
fn stuck(still: Duration, quiet: Option<Duration>) -> bool {
    still >= LOST || still >= STUCK && quiet.is_none_or(|quiet| quiet > TICK * 3)
}

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// Nodes built into `arti`: it turns to them for the first network list, and the countries apply to them too.
fn first_nodes(avoid: &[Country]) -> Vec<FallbackDirBuilder> {
    let db = GeoipDb::new_embedded();
    let known = NetworkConfig::default();
    let fits = |f: &&FallbackDir| {
        f.addrs().all(|a| country(&db, a.ip()).is_none_or(|c| !avoid.contains(&c)))
    };
    let known = known.fallback_caches().iter().filter(fits).map(|f| {
        let mut to = FallbackDir::builder();
        to.rsa_identity(*f.rsa_identity()).ed_identity(*f.ed_identity());
        f.addrs().for_each(|a| to.orports().push(a));
        to
    });
    known.collect()
}

/// Disguises inside the program itself, for a system that lets it start no others (iOS). `open` gets names, `obfs4 snowflake`,
/// and gives the number to close them by and a line `obfs4 127.0.0.1:4321` for each that has opened.
#[derive(Clone, Copy)]
pub struct Inside {
    pub open: fn(&str) -> (i64, String),
    pub close: fn(i64),
}

static INSIDE: OnceLock<Inside> = OnceLock::new();

/// From now on they take the place of programs. Once for the whole process.
pub fn disguise_inside(with: Inside) {
    _ = INSIDE.set(with);
}

/// Closes what was opened inside.
struct Opened(Inside, i64);

impl Drop for Opened {
    fn drop(&mut self) {
        (self.0.close)(self.1);
    }
}

/// The program that disguises bridges. We start it ourselves: `arti` closes its own only when it writes one more
/// line, and `lyrebird` is silent after the start, so every new session would leave an extra process.
struct Disguise {
    /// Which bridge is hidden at which address.
    methods: Vec<(String, SocketAddr)>,
    /// Closes together with us. None for one inside.
    program: Option<tokio::process::Child>,
    _inside: Option<Opened>,
    /// The end of input tells the program to exit, and `Child::wait` would close it itself.
    _input: Option<tokio::process::ChildStdin>,
}

impl Disguise {
    fn inside(with: Inside, names: &[&str]) -> Self {
        let (number, doors) = (with.open)(&names.join(" "));
        let door = |line: &str| {
            let (name, at) = line.split_once(' ')?;
            Some((name.to_owned(), at.parse().ok()?))
        };
        let methods = doors.lines().filter_map(door).collect();
        Self { methods, program: None, _inside: Some(Opened(with, number)), _input: None }
    }

    /// The contract with the program is the pt-spec of the Tor project.
    async fn start(names: &[&str], program: &Path, dir: &Path) -> io::Result<Self> {
        let mut command = tokio::process::Command::new(program);
        // CREATE_NO_WINDOW: a console program would open a black window.
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        // It is somebody else's program.
        let mut child = command
            .env_remove("MSGR_PASSWORD")
            .env("TOR_PT_MANAGED_TRANSPORT_VER", "1")
            .env("TOR_PT_STATE_LOCATION", dir.join("pt"))
            .env("TOR_PT_EXIT_ON_STDIN_CLOSE", "1")
            .env("TOR_PT_CLIENT_TRANSPORTS", names.join(","))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut lines =
            BufReader::new(child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?).lines();
        let mut methods = Vec::new();
        let ready = async {
            while let Some(line) = lines.next_line().await? {
                match line.split(' ').collect::<Vec<_>>()[..] {
                    ["CMETHOD", name, "socks5", at] => {
                        let at: SocketAddr = at.parse().map_err(io::Error::other)?;
                        methods.push((name.to_owned(), at));
                    }
                    ["CMETHODS", "DONE"] => return Ok(()),
                    _ => {}
                }
            }
            Err(io::Error::from(io::ErrorKind::UnexpectedEof))
        };
        tokio::time::timeout(STUCK, ready).await??;
        if methods.is_empty() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        // We read on and throw it away: a closed or full pipe would stop the program.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        Ok(Self { methods, _input: child.stdin.take(), program: Some(child), _inside: None })
    }
}

/// Waits until at least one program closes. With none it never returns. One that closes right after the start (`since`)
/// would do so each time: while there are others or `plain` bridges, we go on without it.
async fn gone(disguises: &mut [Disguise], plain: bool, since: Instant) {
    let mut ends: FuturesUnordered<_> =
        disguises.iter_mut().filter_map(|d| Some(d.program.as_mut()?.wait())).collect();
    while ends.next().await.is_some() {
        if since.elapsed() >= STUCK || ends.is_empty() && !plain {
            return;
        }
    }
    std::future::pending().await
}

fn settings(
    dir: &Path,
    rules: &Rules,
    bridges: &[String],
    disguises: &[Disguise],
) -> Result<TorClientConfig, BuildError> {
    let mut b = TorClientConfigBuilder::from_directories(dir.join("state"), dir.join("cache"));
    let keys = tor_keymgr::config::ArtiKeystoreKind::Ephemeral;
    b.storage().keystore().primary().kind(ExplicitOrAuto::Explicit(keys));
    b.address_filter().allow_onion_addrs(true);
    // Without them a long-lived service can be traced to its entry node. They do not turn on by themselves.
    b.vanguards().mode(ExplicitOrAuto::Explicit(VanguardMode::Full));
    let bridged = !bridges.is_empty();
    if !covered(rules, bridged) {
        b.channel().padding(PaddingLevel::None);
    }
    b.override_net_params().insert("cbtmintimeout".to_owned(), SHORTEST_CIRCUIT_MS);
    // Six by default, all with one descriptor, and nobody could join the later ones: we come again
    // ourselves and take a fresh one.
    b.circuit_timing().hs_intro_rend_attempts(1);
    // For the first hour it keeps ways out to web sites and for their names ready, and we never go to any.
    b.preemptive_circuits().set_initial_predicted_ports(vec![]);
    b.preemptive_circuits().prediction_lifetime(Duration::ZERO);
    if !bridged {
        // `arti` learns the circuit build timeout from earlier runs, and every run of ours is the first: one
        // hung circuit would hold the connection for a minute.
        b.override_net_params().insert("cbtinitialtimeout".to_owned(), FIRST_CIRCUIT_MS);
        // It wants 20 entry nodes at hand, we allow it a few: it went through the whole list of
        // relays every second to find the rest.
        let enough = ENTRIES as i32;
        b.override_net_params().insert("guard-min-filtered-sample-size".to_owned(), enough);
    }
    if !bridged && !rules.avoid_entry.is_empty() {
        let first = first_nodes(&rules.avoid_entry);
        if first.is_empty() {
            return Err("every country is excluded".into());
        }
        b.tor_network().set_fallback_caches(first);
    }
    if bridged {
        for (name, at) in disguises.iter().flat_map(|d| &d.methods) {
            let mut transport = TransportConfigBuilder::default();
            transport.protocols(vec![name.parse()?]).proxy_addr(*at);
            b.bridges().transports().push(transport);
        }
        for line in bridges {
            b.bridges().bridges().push(line.parse::<BridgeConfigBuilder>()?);
        }
        b.bridges().enabled(BoolOrAuto::Explicit(true));
    }
    Ok(b.build()?)
}

/// The same bridges as in Tor Browser: `tools/bridges.py` takes them from the Tor Project.
const BUILT_IN: &str = include_str!("../bridges.txt");

/// Groups of built-in bridges, the fastest first. Only those whose program is installed.
fn built_in(avoid: &[Country]) -> Vec<Vec<String>> {
    let db = GeoipDb::new_embedded();
    let allowed = |line: &str| {
        let at = line.split(' ').nth(1).and_then(|at| at.parse::<SocketAddr>().ok());
        // Nobody knows where the relay behind Snowflake is, its address here stands for nothing.
        let at = at.filter(|_| transport(line) != Some("snowflake"));
        avoid.is_empty()
            || at.and_then(|at| country(&db, at.ip())).is_some_and(|c| !avoid.contains(&c))
    };
    let group = |kind| {
        let ours = |l: &&str| transport(l) == Some(kind) && allowed(l);
        BUILT_IN.lines().filter(ours).map(str::to_owned).collect::<Vec<_>>()
    };
    let all = ["obfs4", "snowflake"].into_iter().map(group);
    all.filter(|g| !g.is_empty() && missing(g).is_empty()).collect()
}

/// Ways into Tor in the order they are tried, an empty list of bridges is the direct one. Whoever
/// added bridges is most likely cut off from the direct way.
fn ways(rules: &Rules) -> Vec<Vec<String>> {
    let own = Some(rules.bridges.clone()).filter(|b| !b.is_empty());
    let direct = (!rules.only_bridges).then(Vec::new);
    own.into_iter().chain(direct).chain(built_in(&rules.avoid_entry)).collect()
}

/// Only through bridges, and there are none: neither the person's own nor built-in ones that work here.
pub fn no_way(rules: &Rules) -> bool {
    ways(rules).is_empty()
}

/// Parses what a person typed or what was read from a QR code: one bridge per line.
/// The QR of bridges.torproject.org carries a list like `['obfs4 …', 'obfs4 …']`.
pub fn parse_bridges(text: &str) -> crate::Result<Vec<String>> {
    const MAX: usize = 32;
    let text = text.trim();
    let list = text.strip_prefix('[').and_then(|t| t.strip_suffix(']'));
    let lines: Vec<String> = match list {
        Some(list) => list.split(['\'', '"']).map(str::to_owned).collect(),
        None => text.lines().map(str::to_owned).collect(),
    };
    let lines: Vec<String> = lines
        .into_iter()
        .map(|l| l.trim().trim_start_matches("Bridge ").trim().to_owned())
        .filter(|l| !l.is_empty() && !l.starts_with('#') && l != ",")
        .collect();
    if lines.is_empty() || lines.len() > MAX || lines.iter().any(|l| l.len() > 1024) {
        return Err(crate::Error::Limit);
    }
    let good = |l: &String| l.parse::<BridgeConfigBuilder>().is_ok_and(|b| b.build().is_ok());
    if lines.iter().all(good) { Ok(lines) } else { Err(crate::Error::Format) }
}

/// Two-letter country codes separated by a comma or a space; `5eyes`, `9eyes` and `14eyes` mean all
/// such countries at once. Empty means none.
pub fn parse_countries(text: &str) -> crate::Result<Vec<Country>> {
    let mut all = Vec::new();
    for word in text.split([',', ' ']).filter(|w| !w.is_empty()) {
        match word.to_ascii_lowercase().as_str() {
            "5eyes" => all.extend(&EYES[..5]),
            "9eyes" => all.extend(&EYES[..9]),
            "14eyes" => all.extend(EYES),
            _ => {
                let code: Country = word.as_bytes().try_into().map_err(|_| crate::Error::Format)?;
                if !code.iter().all(u8::is_ascii_alphabetic) {
                    return Err(crate::Error::Format);
                }
                all.push(code.map(|c| c.to_ascii_uppercase()));
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    Ok(all)
}

pub fn show_countries(all: &[Country]) -> String {
    let words: Vec<String> =
        all.iter().map(|c| c.iter().map(|b| char::from(*b)).collect()).collect();
    words.join(", ")
}

/// Disguise names in bridge lines and the programs that know them.
const PROGRAMS: [(&str, &[&str]); 4] = [
    ("obfs4", &["lyrebird", "obfs4proxy"]),
    ("webtunnel", &["lyrebird", "webtunnel-client"]),
    ("snowflake", &["snowflake-client", "lyrebird"]),
    ("meek_lite", &["lyrebird", "obfs4proxy"]),
];

fn transport(line: &str) -> Option<&str> {
    // A bridge without a disguise starts with the address right away.
    let name = line.split_whitespace().next()?;
    (name.parse::<SocketAddr>().is_err()).then_some(name)
}

/// The first of these programs, and any of those that came with us before any of those that lie elsewhere.
fn find(programs: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let name = |program: &&str| match std::env::consts::OS {
        // Android lets only what came in the package as a library be run.
        "android" => format!("lib{program}.so"),
        _ => format!("{program}{}", std::env::consts::EXE_SUFFIX),
    };
    // On Windows and macOS it lies beside our own program.
    let ours = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned()));
    ours.into_iter()
        .chain(std::env::split_paths(&path))
        // An empty entry would mean the folder we were started in, and anybody may have put a file there.
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| programs.iter().map(move |program| dir.join(name(program))))
        .find(|file| runs(file))
}

fn runs(file: &Path) -> bool {
    #[cfg(unix)]
    let may = |about: std::fs::Metadata| {
        std::os::unix::fs::PermissionsExt::mode(&about.permissions()) & 0o111 != 0
    };
    #[cfg(not(unix))]
    let may = |_| true;
    file.is_file() && file.metadata().is_ok_and(may)
}

/// Disguises for which the computer has no program: the person must be told what is missing.
/// All of them are in the `lyrebird` package of the Tor project.
pub fn missing(bridges: &[String]) -> Vec<String> {
    let known = |name: &str| {
        let programs = PROGRAMS.iter().find(|(n, _)| *n == name);
        programs.is_some_and(|(_, p)| INSIDE.get().is_some() || find(p).is_some())
    };
    let mut names: Vec<String> =
        bridges.iter().filter_map(|l| transport(l)).map(str::to_owned).collect();
    names.sort();
    names.dedup();
    names.retain(|n| !known(n));
    names
}

fn transports(bridges: &[String]) -> Vec<(Vec<&'static str>, PathBuf)> {
    let mut out: Vec<(Vec<&'static str>, PathBuf)> = Vec::new();
    for (name, programs) in PROGRAMS {
        if !bridges.iter().any(|l| transport(l) == Some(name)) {
            continue;
        }
        let Some(program) = find(programs) else { continue };
        match out.iter_mut().find(|(_, p)| *p == program) {
            Some((names, _)) => names.push(name),
            None => out.push((vec![name], program)),
        }
    }
    out
}

fn country(db: &GeoipDb, ip: IpAddr) -> Option<Country> {
    db.lookup_country_code(ip)?.as_ref().as_bytes().try_into().ok()
}

/// The choice of entry nodes. An ordinary Tor client remembers them in an open file, we keep them in `Entries`: a new
/// node at every start would sooner or later lead to a hostile one. The node with the smallest `-ln(hash) / weight` is
/// taken: fast ones more often, but always the same one for this seed. From the other nodes we remove the "fit for entry"
/// flag right in the network list, so `arti` does not turn to a random one even while starting.
#[derive(Debug)]
struct Choice {
    /// How many entry nodes to leave. `None` means we enter through bridges.
    entries: Option<usize>,
    /// The fingerprint of the seed: the seed itself must not get into debug output.
    seed: Hidden,
    kept: Arc<watch::Sender<Entries>>,
    avoid_entry: Vec<Country>,
    /// The network list was received.
    seen: AtomicBool,
}

struct Hidden(Key);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("…")
    }
}

impl Choice {
    fn new(
        rules: &Rules,
        entries: Option<usize>,
        seed: &Key,
        kept: &Arc<watch::Sender<Entries>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            entries,
            seed: Hidden(seed.clone()),
            kept: kept.clone(),
            avoid_entry: rules.avoid_entry.clone(),
            seen: false.into(),
        })
    }

    fn mark(&self, relays: &mut [MdRouterStatus]) {
        self.seen.store(true, Ordering::Relaxed);
        let Some(count) = self.entries else { return };
        let db = GeoipDb::new_embedded();
        let forbidden = |r: &MdRouterStatus| {
            let ips = std::iter::once(IpAddr::from(r.r.ip)).chain(r.a.iter().map(SocketAddr::ip));
            let known = |ip| country(&db, ip).is_some_and(|c| self.avoid_entry.contains(&c));
            !self.avoid_entry.is_empty() && ips.into_iter().any(known)
        };
        let needed = RelayFlag::Guard | RelayFlag::Fast | RelayFlag::Stable | RelayFlag::V2Dir;
        let fit = |r: &MdRouterStatus| {
            // The network keeps exit nodes for exit.
            r.flags.known.is_superset(needed) && !r.is_flagged_exit() && !forbidden(r)
        };
        let all = relays.iter().filter(|r| fit(r)).map(|r| {
            let speed = if let RelayBandwidth::Measured(kb) = r.bandwidth() { *kb } else { 0 };
            (r.r.identity.0.to_bytes(), f64::from(speed))
        });
        // A clock that went back must not mix relays of two terms in one list.
        let term = term(&self.seed.0, days()).max(self.kept.borrow().term);
        let row = row(&all.collect::<Vec<_>>(), &self.seed.0, term);
        let mut chosen = Vec::new();
        self.kept.send_if_modified(|kept| {
            let was = kept.clone();
            chosen = kept.choose(term, &row, count);
            *kept != was
        });
        for r in relays.iter_mut() {
            if !chosen.contains(&r.r.identity.0.to_bytes()) {
                r.flags.known -= RelayFlag::Guard;
            }
        }
    }
}

impl DirFilter for Choice {
    // It exists only in `vendor/tor-dirmgr`: with the unchanged crate this does not build.
    fn filter_relays(&self, relays: &mut [MdRouterStatus]) {
        self.mark(relays);
    }
}

/// A node and its weight.
type Candidate = (Id, f64);

/// The term number: for every person it changes on their own day.
fn term(seed: &Key, day: u64) -> u64 {
    let shift: [u8; 8] = short_hash(&[b"msgr/v2/entry/shift", &seed[..]]);
    (day + u64::from_be_bytes(shift) % ENTRY_DAYS) / ENTRY_DAYS
}

/// The row is common to all places, and so is the replacement of a vanished one: over a term a person meets fewer
/// different nodes than with a separate row for each place (docs/calc/entries.py).
fn row(relays: &[Candidate], seed: &Key, term: u64) -> Vec<Id> {
    let score = |(id, speed): &Candidate| {
        let hash: [u8; 8] = short_hash(&[b"msgr/v2/entry", &seed[..], &term.to_be_bytes(), id]);
        let uniform = (u64::from_be_bytes(hash) as f64 + 1.0) / (u64::MAX as f64 + 1.0);
        -uniform.ln() / speed
    };
    let mut row: Vec<_> = relays.iter().filter(|r| r.1 > 0.0).map(|r| (score(r), r.0)).collect();
    row.sort_by(|a, b| a.0.total_cmp(&b.0));
    row.into_iter().map(|r| r.1).collect()
}

/// Without our changes `arti` would write the state to disk and cut off slow downloads: then these names do not exist and the
/// build fails.
const _: [(); 2] = [tor_hsservice::IN_MEMORY, tor_dirclient::PATIENT];

/// A new directory for Tor: it gets only empty directories and lock files. `None` means there is nowhere to make it, and the
/// network must not be started.
pub fn state_dir() -> Option<PathBuf> {
    let found = std::env::temp_dir();
    // Leftovers of programs that crashed: there was no one to remove their directories.
    // shortcut: without /proc (macOS, Windows) empty directories wait for the system to clear its temporary ones.
    let seen = std::path::Path::new("/proc/self").exists();
    for entry in std::fs::read_dir(&found).into_iter().flatten().flatten().filter(|_| seen) {
        let name = entry.file_name();
        // Only names like the one below: the directory is common.
        let owner = name.to_str().and_then(|n| n.strip_prefix("msgr-tor-")?.split_once('-'));
        let owner =
            owner.filter(|(_, tail)| tail.len() == 8 && u32::from_str_radix(tail, 16).is_ok());
        let pid = owner.and_then(|(pid, _)| pid.parse::<u32>().ok());
        let gone =
            |pid| matches!(std::path::Path::new(&format!("/proc/{pid}")).try_exists(), Ok(false));
        // The processes of another container are not seen from here, but a session in it holds its directory.
        if pid.is_some_and(gone)
            && let Ok(dir) = File::open(entry.path())
            && dir.try_lock().is_ok()
            // Cleared away by another process and made anew since it was opened, it is in use.
            && same(&dir, &entry.path())
        {
            // The lock is held until all of it is gone.
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let tail = u32::from_be_bytes(random().ok()?);
    let dir = found.join(format!("msgr-tor-{}-{tail:08x}", std::process::id()));
    // Made right away: later the failure would look like trouble with the network. And it stays, so that nobody takes the name.
    private(&dir).ok()?;
    Some(dir)
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;

    const OBFS4: &str = "obfs4 192.0.2.55:38114 316E643333645F6D79216558614D3931657A5F5F \
        cert=YXJlIGZyZXF1ZW50bHkgZnVsbCBvZiBsaXR0bGUgbWVzc2FnZXMgeW91IGNhbiBmaW5kLg iat-mode=0";
    const PLAIN: &str = "192.0.2.66:9001 8C00000DFE0046ABCDFAD191144399CB520C29E8";

    fn relays(count: u32) -> Vec<Candidate> {
        let id = |i: u32| std::array::from_fn(|at| if at < 4 { i.to_be_bytes()[at] } else { 0 });
        (0..count).map(|i| (id(i), f64::from(1 + i % 10))).collect()
    }

    fn pick(all: &[Candidate], seed: &Key, day: u64, count: usize) -> Vec<Id> {
        let mut row = row(all, seed, term(seed, day));
        row.truncate(count);
        row
    }

    /// The bridge program lives exactly as long as the session, though it is silent all the time itself.
    #[cfg(unix)]
    #[tokio::test]
    async fn disguise_does_not_outlive_its_session() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            Temporary::new(std::env::temp_dir().join(format!("msgr-pt-{}", std::process::id())))
                .unwrap();
        let program = dir.0.join("lyrebird");
        let write = |says: &str| {
            let text = format!(
                "#!/bin/sh\necho $$ > {}/pid\n{says}\nexec cat > /dev/null\n",
                dir.0.display()
            );
            std::fs::write(&program, text).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let start = || Disguise::start(&["obfs4"], &program, &dir.0);
        write(
            "echo VERSION 1; echo CMETHOD $TOR_PT_CLIENT_TRANSPORTS socks5 127.0.0.1:4321; echo CMETHODS DONE",
        );
        let mut disguise = start().await.unwrap();
        assert_eq!(disguise.methods, [("obfs4".to_owned(), "127.0.0.1:4321".parse().unwrap())]);
        let rules = Rules { bridges: vec![OBFS4.into()], ..Rules::default() };
        assert!(settings(&dir.0, &rules, &rules.bridges, std::slice::from_ref(&disguise)).is_ok());
        let pid = std::fs::read_to_string(dir.0.join("pid")).unwrap();
        let alive = || Path::new("/proc").join(pid.trim()).join("fd").read_dir().is_ok();
        // Only there a process can be looked at like this.
        let lives = || alive() || !cfg!(target_os = "linux");
        assert!(lives());
        let now = Instant::now();
        let watched = gone(std::slice::from_mut(&mut disguise), false, now);
        let end = tokio::time::timeout(Duration::from_millis(300), watched).await;
        assert!(end.is_err() && lives(), "the waiting itself closed the program");
        drop(disguise);
        for _ in 0..100 {
            if alive() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        assert!(!alive(), "the old program remained");

        write("echo CMETHOD obfs4 socks5 127.0.0.1:4321; echo CMETHODS DONE; exit 1");
        let mut closed = [start().await.unwrap()];
        let end = tokio::time::timeout(STUCK, gone(&mut closed, false, now));
        end.await.expect("the end of the program is seen");
        // With a plain bridge beside it, only the end of one that has worked for a while matters.
        let before = now.checked_sub(STUCK).unwrap();
        for (since, ends) in [(now, false), (before, true)] {
            let wait = Duration::from_millis(50);
            let end = tokio::time::timeout(wait, gone(&mut closed, true, since)).await;
            assert_eq!(end.is_ok(), ends);
        }
        let nobody = tokio::time::timeout(Duration::from_millis(50), gone(&mut [], false, before));
        assert!(nobody.await.is_err());

        for bad in [
            "echo CMETHODS DONE",
            "echo CMETHOD obfs4 socks5 где-то",
            "echo VERSION-ERROR no-version; exit 1",
        ] {
            write(bad);
            assert!(start().await.is_err(), "{bad}");
        }
    }

    /// A short gap is forgiven, a real loss ends the session.
    #[tokio::test(start_paused = true)]
    async fn only_a_lasting_loss_counts() {
        let began = tokio::time::Instant::now();
        // Away for two looks, back for one, then gone for good.
        let mut looks = [false, false, true].into_iter();
        let looks = Mutex::new(move || looks.next().unwrap_or(false));
        unplugged(|| looks.lock().unwrap()()).await;
        assert_eq!(began.elapsed(), TICK * 6);
    }

    /// A restart changes nothing, and a vanished node does not touch the others.
    #[test]
    fn entries_stay_the_same_without_being_written_down() {
        let (all, seed) = (relays(2000), Zeroizing::new([7; 32]));
        let first = pick(&all, &seed, 20_000, 3);
        assert_eq!(first.len(), 3);
        assert_eq!(pick(&all, &seed, 20_000, 3), first);
        let mut turned = all.clone();
        turned.reverse();
        assert_eq!(pick(&turned, &seed, 20_000, 3), first, "the order in the list does not matter");
        assert_ne!(pick(&all, &Zeroizing::new([8; 32]), 20_000, 3), first);

        let row = |day| pick(&all, &seed, day, 3);
        let changes = (20_000..20_240).filter(|day| row(*day) != row(day + 1)).count();
        assert_eq!(changes, 2, "once in 120 days");

        let more = pick(&all, &seed, 20_000, 6);
        assert_eq!(more[..3], first, "the old ones stay among a bigger number too");
        for gone in 0..3 {
            let mut fewer = all.clone();
            fewer.retain(|r| r.0 != first[gone]);
            let next = pick(&fewer, &seed, 20_000, 3);
            assert!(next.contains(&more[3]), "everyone has the same replacement");
            assert_eq!(next.iter().filter(|id| first.contains(id)).count(), 2);
        }
        assert!(pick(&[], &seed, 1, 3).is_empty());
    }

    #[test]
    fn a_kept_entry_returns_to_its_place() {
        let row: Vec<Id> = (0..100u8).map(|i| [i; 20]).collect();
        let mut kept = Entries::default();
        assert_eq!(kept.choose(5, &row, 3), row[..3]);
        assert!(!format!("{kept:?}").contains('1'));
        assert_eq!(kept.choose(5, &row[1..], 3), row[1..4], "the first is gone, the next in line");
        let faster = [&[[200; 20]], &row[..]].concat();
        assert_eq!(
            kept.choose(5, &faster, 3),
            row[..3],
            "it came back, and the new fast one did not push it out"
        );
        assert_eq!(kept.choose(5, &faster, 6)[..4], row[..4]);
        assert_eq!(kept.choose(5, &faster, 3), row[..3], "after the spares, the old ones again");
        for i in 0..200u8 {
            assert_eq!(kept.choose(5, &[[i; 20]], 3), [[i; 20]]);
        }
        assert_eq!(kept.nodes.len(), KEPT);
        assert_eq!(kept.choose(6, &row, 3), row[..3]);
        assert_eq!(kept.nodes.len(), 3, "new period, new list");
        assert_eq!(kept.choose(5, &row[1..], 3), row[1..4], "the clock went back");
        assert_eq!(kept.nodes.len(), 4);
        assert!(kept.choose(6, &[], 3).is_empty());
    }

    /// A lost connection and a day of IPv6 are not another network yet.
    #[test]
    fn a_slow_link_is_not_a_closed_one() {
        let secs = Duration::from_secs;
        assert!(!stuck(secs(59), None), "too early to say");
        assert!(stuck(secs(60), None) && stuck(secs(60), Some(secs(16))));
        assert!(
            !stuck(secs(60), Some(secs(1))) && !stuck(secs(299), Some(secs(15))),
            "the list still comes"
        );
        assert!(stuck(secs(300), Some(secs(0))), "drop by drop is no way in either");
    }

    #[test]
    fn another_network_is_told_from_a_pause() {
        let [a, b, c, d] = ["10.0.0.2", "10.0.1.2", "2001:db8::1", "2001:db8::2"]
            .map(|at| Some(at.parse::<IpAddr>().unwrap()));
        for (was, now, other, back) in [
            ([a, c], [a, c], false, false),
            ([a, c], [b, c], true, true),
            ([a, c], [None, c], false, false),
            ([a, c], [a, d], false, false),
            ([None, c], [a, d], true, true),
            ([None, c], [None, None], false, false),
            ([None, None], [a, None], false, true),
            ([a, None], [None, c], true, true),
            ([None, c], [a, None], true, true),
            ([None, c], [a, c], false, true),
        ] {
            assert_eq!(moved(&was, &now), other, "{was:?} {now:?}");
            assert_eq!(arrived(&was, &now), back, "{was:?} {now:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_is_here_does_not_wait_and_the_ways_go_on_in_turn() {
        if own_addresses() == [None; 2] {
            return;
        }
        // Without a folder every try fails at once.
        let rules = Rules { bridges: vec!["192.0.2.1:443".into()], ..Rules::default() };
        let tor = Tor::new(None, Zeroizing::new([1; 32]), rules, Entries::default());
        tor.hasten();
        tor.set(State::Ready);
        tor.hasten();
        assert!(tor.soon.notified().now_or_never().is_none(), "nothing to hasten");
        tor.set(State::Off);
        let steps = || tor.journal().borrow().iter().map(|(_, s)| s.clone()).collect::<Vec<_>>();
        let look = async {
            // Said during a try, it holds for the pause after it.
            tor.hasten();
            let began = tokio::time::Instant::now();
            let mut state = tor.state();
            // Two at once are one request: the first pause is skipped, not the second.
            tor.hasten();
            for tries in [2, 3] {
                while steps().len() < tries * 2 {
                    state.changed().await.unwrap();
                }
                assert!(began.elapsed() < Duration::from_secs(9));
                if tries == 2 {
                    // Not the first way again, as after "reconnect".
                    let turns = [Step::Search(1), Step::Failed, Step::Search(0), Step::Failed];
                    assert_eq!(steps(), turns);
                    tokio::time::sleep(Duration::from_secs(8)).await;
                    assert_eq!(steps().len(), 4, "once is one try, not all of them");
                    tor.hasten();
                }
            }
        };
        tokio::select! {
            // The try begins first: what is said before it is answered by the try itself.
            biased;
            () = tor.run() => {}
            () = look => {}
        }
    }

    // Elsewhere a directory can be neither opened like a file nor removed while it is open.
    #[cfg(unix)]
    #[test]
    fn a_directory_removed_while_we_wait_is_made_again() {
        let dir = std::env::temp_dir().join(format!("msgr-held-{}", std::process::id()));
        private(&dir).unwrap();
        let other = File::open(&dir).unwrap();
        other.lock().unwrap();
        std::thread::scope(|s| {
            let ours = s.spawn(|| held(&dir).unwrap().unwrap());
            std::thread::sleep(Duration::from_millis(100));
            std::fs::remove_dir(&dir).unwrap();
            drop(other);
            let _ours = ours.join().unwrap();
            assert!(File::open(&dir).unwrap().try_lock().is_err(), "nobody else may clear it");
        });
        std::fs::remove_dir(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_blink_is_not_a_new_network() {
        let [a, b, v6] = ["10.0.0.2", "10.0.1.2", "2001:db8::1"]
            .map(|at| [Some(at.parse::<IpAddr>().unwrap()), None]);
        let gone = [None; 2];
        let (both, half) = ([a[0], v6[0]], [None, v6[0]]);
        for (looks, new) in [
            (vec![a, gone, a, a], false),
            (vec![a, gone, a, gone, a], false),
            (vec![a, gone, b], true),
            (vec![a, gone, gone, a], true),
            (vec![gone, a], true),
            (vec![both, half, both, both], false),
            (vec![both, half, half, both], true),
            (vec![both, a, half, both, both], false),
            (vec![both, a, a, half, half], true),
        ] {
            let last = *looks.last().unwrap();
            let mut next = looks.clone().into_iter();
            let first = next.next().unwrap_or(last);
            let watch = changed(first, || next.next().unwrap_or(last), Duration::from_millis(1));
            let seen = tokio::time::timeout(Duration::from_millis(100), watch).await;
            assert_eq!(seen.is_ok(), new, "{looks:?}");
        }
    }

    #[test]
    fn fast_relays_are_chosen_as_often_as_they_should() {
        let all = relays(100);
        let picks = (0..3000u32).flat_map(|i| {
            let mut seed = [0; 32];
            seed[..4].copy_from_slice(&i.to_be_bytes());
            pick(&all, &Zeroizing::new(seed), 1, 3)
        });
        let fast = picks.filter(|id| id[3] % 10 == 9).count();
        // Weight 10 of 55 in every ten: 18 % of the choices.
        assert!((1450..1820).contains(&fast), "{fast}");
    }

    /// A network list of such nodes: the address and the flags.
    fn network(relays: &[(&str, &str)]) -> Vec<MdRouterStatus> {
        const HEAD: &str = "network-status-version 3 microdesc
vote-status consensus
consensus-method 28
valid-after 2026-08-07 12:42:40
fresh-until 2026-08-07 12:43:00
valid-until 2026-08-07 12:43:20
voting-delay 4 4
client-versions
server-versions
known-flags Exit Fast Guard HSDir Running Stable V2Dir Valid
recommended-client-protocols Cons=1-2
recommended-relay-protocols Cons=1-2
required-client-protocols Cons=1-2
required-relay-protocols Cons=1
dir-source test 5696AB38CB3852AFA476A5C07B2D4788963D5567 127.0.0.1 127.0.0.1 7001 5001
contact test
vote-digest 32902D6653D3CBD4F709C1E788E7188A4514B469
";
        const ID: &str = "5696AB38CB3852AFA476A5C07B2D4788963D5567";
        let letters = (b'A'..=b'Z').chain(b'a'..=b'z').map(char::from);
        let list = letters.zip(relays).map(|(c, (ip, flags))| {
            format!(
                "r test A{c}{} 2026-08-07 12:40:41 {ip} 9001 0\nm {}\ns {flags}\nv Tor 0.4.9\n\
                 pr Cons=1-2 DirCache=1-2 Link=1-5\nw Bandwidth=1000\n",
                "A".repeat(25),
                "A".repeat(43),
            )
        });
        let sign = format!(
            "directory-footer\nbandwidth-weights Wbd=3333\ndirectory-signature sha256 {ID} {ID}\n\
             -----BEGIN SIGNATURE-----\nAAAA\n-----END SIGNATURE-----\n"
        );
        let text = HEAD.to_owned() + &list.collect::<String>() + &sign;
        let parsed = tor_netdoc::doc::netstatus::MdConsensus::parse(&text).unwrap().2;
        let mut out = Vec::new();
        let _ = parsed.dangerously_map(|mut c| c.modify_relays(|relays| out = relays.clone()));
        out
    }

    /// `arti` 0.49 silently stopped asking our filter: we check on the list it actually lives by.
    #[ignore = "needs the Tor network"]
    #[tokio::test(flavor = "multi_thread")]
    async fn arti_enters_only_where_we_chose() {
        let us = *b"US";
        let rules = Rules { avoid_entry: vec![us], ..Rules::default() };
        let mut chosen = Vec::new();
        for rules in [Rules::default(), Rules::default(), rules] {
            // Without memory every time: the row is the same by itself.
            let tor =
                Tor::new(state_dir(), Zeroizing::new([7; 32]), rules.clone(), Entries::default());
            let runner = tor.clone();
            let run = tokio::spawn(async move { runner.run().await });
            tor.state().wait_for(|s| *s == State::Ready).await.unwrap();
            let client = tor.client.borrow().clone().unwrap();
            let net = client.dirmgr().unwrap().timely_netdir().unwrap();
            let entry = |r: &tor_netdir::Relay<'_>| r.low_level_details().is_suitable_as_guard();
            let guards: Vec<_> =
                net.relays().filter(entry).map(|r| r.rsa_id().to_string()).collect();
            assert!((1..=ENTRIES).contains(&guards.len()), "{}", guards.len());
            let db = GeoipDb::new_embedded();
            let american =
                |r: tor_netdir::Relay<'_>| r.addrs().any(|a| country(&db, a.ip()) == Some(us));
            assert!(rules.avoid_entry.is_empty() || !net.relays().filter(entry).any(american));
            chosen.push(guards);
            run.abort();
        }
        assert_eq!(chosen[0], chosen[1], "after a restart the entry nodes are different");
    }

    /// Only the chosen relays stay fit for the entry, and none of them is in a forbidden country.
    #[test]
    fn the_list_of_relays_is_marked_before_anyone_uses_it() {
        const ALL: &str = "Fast Guard HSDir Running Stable V2Dir Valid";
        let mut all = vec![("8.8.8.8", ALL); 40];
        all.push(("192.0.2.1", "Exit Fast Guard Running Stable V2Dir Valid"));
        all.push(("192.0.2.2", "Guard Running Stable V2Dir Valid"));
        let guards = |all: &[MdRouterStatus]| {
            let places = all.iter().enumerate().filter(|(_, r)| r.is_flagged_guard());
            places.map(|(at, _)| at).collect::<Vec<_>>()
        };
        let seed = Zeroizing::new([7; 32]);
        let kept = Arc::new(watch::Sender::new(Entries::default()));
        let mark = |rules: &Rules, entries| {
            let choice = Choice::new(rules, entries, &seed, &kept);
            let mut own = network(&all);
            choice.filter_relays(&mut own);
            assert!(choice.seen.load(Ordering::Relaxed) && !format!("{choice:?}").contains('7'));
            own
        };
        let mut rules = Rules::default();
        let chosen = guards(&mark(&rules, Some(3)));
        assert!((1..=3).contains(&chosen.len()) && chosen.iter().all(|at| *at < 40));
        let known = kept.borrow().clone();
        assert_eq!(known.nodes.len(), chosen.len());
        assert_eq!(guards(&mark(&rules, Some(3))), chosen);
        assert_eq!(
            guards(&mark(&rules, None)).len(),
            42,
            "with bridges there is nothing to choose"
        );
        // The clock went back a term: replacements come from the row of the remembered term.
        let later = Entries { term: known.term + 1, nodes: Vec::new() };
        let mut same = network(&all);
        let candidates: Vec<_> =
            same.iter_mut().take(40).map(|r| r.r.identity.0.to_bytes()).collect();
        kept.send_replace(later.clone());
        mark(&rules, Some(3));
        let nodes = kept.send_replace(known.clone()).nodes;
        assert!(nodes.iter().all(|id| candidates.contains(id)));
        let speeds: Vec<_> = nodes.iter().map(|id| (*id, 1.0)).collect();
        assert_eq!(row(&speeds, &seed, later.term), nodes);
        rules.avoid_entry = vec![*b"US"];
        assert!(
            guards(&mark(&rules, Some(3))).is_empty(),
            "better nowhere than into a forbidden country"
        );
        assert_eq!(*kept.borrow(), known, "when allowed again, the old ones return");
    }

    #[test]
    fn bridges_are_read_from_text_and_from_the_official_code() {
        let text = format!("# мои мосты\n  Bridge {OBFS4}\n\n{PLAIN}\n");
        assert_eq!(parse_bridges(&text).unwrap(), [OBFS4, PLAIN]);
        assert_eq!(parse_bridges(&format!("['{OBFS4}', '{PLAIN}']")).unwrap(), [OBFS4, PLAIN]);
        for bad in ["", "  \n", "[]", "obfs4", "https://example.org", "192.0.2.66"] {
            assert!(parse_bridges(bad).is_err(), "{bad}");
        }
        assert!(parse_bridges(&vec![PLAIN; 33].join("\n")).is_err());
        assert_eq!((transport(OBFS4), transport(PLAIN)), (Some("obfs4"), None));
        assert_eq!(missing(&[PLAIN.into()]), [""; 0]);
        assert_eq!(missing(&["новое 1.2.3.4:5".into(), PLAIN.into()]), ["новое"]);
    }

    #[test]
    fn calls_to_one_contact_share_their_circuits_until_one_stays_silent() {
        let tor = Tor::new(None, Zeroizing::new([1; 32]), Rules::default(), Entries::default());
        let (at, start) = ([7; 32], Instant::now());
        let own = |who, now| {
            let mut ways = tor.ways();
            let ways = ways.entry((who, at)).or_default();
            (0..TRIES).fold(Vec::new(), |mut tried, _| {
                tried.push(ways.take(&tried, now).0);
                tried
            })
        };
        let ended = |own, began, worked| {
            tor.ways().get_mut(&(1, at)).unwrap().ended(own, began, worked);
        };
        let all = own(1, start);
        // The next call joins the meetings that are still going on, another contact never does.
        assert_eq!(own(1, start + MEETING / 2), all);
        assert!(own(2, start).iter().all(|other| !all.contains(other)));
        // The one that worked stays for good, a failed or a stuck one gives way to a new one.
        ended(all[2], start, true);
        ended(all[0], start, false);
        let later = start + MEETING;
        let new = own(1, later);
        assert_eq!(new[0], all[2]);
        assert!(!new[1..].iter().any(|own| all.contains(own)));
        // A meeting that failed before this circuit worked says nothing about it now.
        ended(new[0], start, false);
        assert_eq!(own(1, later), new);
        ended(new[0], later, false);
        assert!(!own(1, later).contains(&new[0]));
        // Whoever has tried one goes on with the others, wherever they stand by now.
        let two = own(1, later);
        ended(two[1], later, true);
        assert_eq!(tor.ways().get_mut(&(1, at)).unwrap().take(&two[..1], later).0, two[1]);
        // No answer: gone is everything that is older than the question, and nothing else.
        tor.forget(1, &at, later);
        let fresh = own(1, later + SLOW);
        assert!(!fresh.iter().any(|own| two.contains(own)));
        tor.forget(1, &at, later);
        assert_eq!(own(1, later + SLOW), fresh);
    }

    #[test]
    fn settings_are_accepted_by_arti() {
        let dir = std::path::Path::new("/nowhere");
        let mut rules = Rules::default();
        assert!(settings(dir, &rules, &[], &[]).is_ok());
        rules.avoid_entry = vec![*b"DE", *b"US"];
        assert!(settings(dir, &rules, &[], &[]).is_ok());
        let fewer = first_nodes(&rules.avoid_entry).len();
        assert!(
            (1..first_nodes(&[]).len()).contains(&fewer),
            "and we do not go there for the first list either"
        );
        assert!(settings(dir, &rules, &[PLAIN.into()], &[]).is_ok());
        let built_in: Vec<_> = BUILT_IN.lines().skip(1).map(str::to_owned).collect();
        assert!(!built_in.is_empty() && parse_bridges(&built_in.join("\n")).is_ok());
    }

    /// The direct way gives a person away, so "only through bridges" must never lead to it.
    #[test]
    fn ways_into_tor_come_in_order() {
        let own = vec![PLAIN.to_owned()];
        let all = |only_bridges, bridges: &[String], avoid: &[Country]| {
            let bridges = bridges.to_vec();
            ways(&Rules { bridges, only_bridges, avoid_entry: avoid.to_vec(), cover: false })
        };
        // The computer may have the program for built-in bridges or not.
        let built_in = built_in(&[]);
        let after = |first: &[&[String]]| {
            [&first.iter().map(|g| g.to_vec()).collect::<Vec<_>>(), &built_in[..]].concat()
        };
        assert_eq!(all(false, &[], &[]), after(&[&[]]));
        assert_eq!(all(false, &own, &[]), after(&[&own, &[]]));
        assert_eq!(all(true, &own, &[]), after(&[&own]));
        assert_eq!(all(true, &[], &[]), built_in);
        let only = Rules { only_bridges: true, ..Rules::default() };
        assert_eq!(no_way(&only), built_in.is_empty());
        let strict = all(true, &[], &EYES);
        assert!(!strict.iter().flatten().any(|l| transport(l) == Some("snowflake")));
    }

    /// An idle connection without cover traffic is not a dead one.
    #[test]
    fn silence_counts_only_after_a_question() {
        let ago = |secs| Instant::now() - Duration::from_secs(secs);
        let secs = Duration::from_secs;
        assert_eq!(unanswered(&mut vec![], secs(600)), Duration::ZERO);
        let mut asked = vec![ago(50), ago(20)];
        assert!(unanswered(&mut asked, secs(600)) >= secs(50));
        let later = unanswered(&mut asked, secs(30));
        assert!((secs(20)..secs(30)).contains(&later), "the second has still no answer");
        assert_eq!(unanswered(&mut asked, secs(3)), Duration::ZERO, "something came since");
        assert!(asked.is_empty());
        let asks = Rules { cover: true, ..Rules::default() };
        assert!(covered(&asks, false) && covered(&Rules::default(), true));
    }

    #[test]
    fn sleep_is_noticed_and_clock_corrections_are_not() {
        let mut clock = Clock::new();
        assert!(!clock.jumped());
        clock.0 -= Duration::from_secs(3600);
        assert!(clock.jumped());
        clock.0 += Duration::from_secs(3600);
        assert!(!clock.jumped(), "the clock was set back");
    }

    #[test]
    fn countries_are_typed_by_hand() {
        assert_eq!(parse_countries(" ru,By  RU ").unwrap(), [*b"BY", *b"RU"]);
        assert_eq!(show_countries(&[*b"BY", *b"RU"]), "BY, RU");
        assert!(parse_countries("").unwrap().is_empty());
        let five = parse_countries("5eyes ru us").unwrap();
        assert_eq!(show_countries(&five), "AU, CA, GB, NZ, RU, US");
        assert_eq!([9, 14].map(|n| parse_countries(&format!("{n}Eyes")).unwrap().len()), [9, 14]);
        for bad in ["Россия", "RUS", "R1", "RU;BY", "6eyes"] {
            assert!(parse_countries(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn countries_are_known() {
        let db = GeoipDb::new_embedded();
        assert_eq!(country(&db, "8.8.8.8".parse().unwrap()), Some(*b"US"));
        assert_eq!(country(&db, "127.0.0.1".parse().unwrap()), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn leftovers_are_cleared_away() {
        let dir = state_dir().unwrap();
        let kept = Temporary::new(dir.join("x")).unwrap();
        assert!(kept.0.exists());
        let other = state_dir().unwrap();
        assert!(other.is_dir() && other.parent() == dir.parent() && other != dir);
        #[cfg(unix)]
        {
            std::fs::remove_dir(&other).unwrap();
            std::os::unix::fs::symlink(&dir, &other).unwrap();
            assert!(held(&other).is_err(), "somebody else's link in the place of ours");
            std::fs::remove_file(&other).unwrap();
        }
        assert!(kept.0.exists(), "cleanup does not touch our own directory");
        let stale = dir.with_file_name("msgr-tor-4194305-0000abcd");
        let other = dir.with_file_name("msgr-tor-4194305-notes");
        for dir in [&stale, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let held = File::open(&stale).unwrap();
        held.lock_shared().unwrap();
        std::fs::remove_dir(state_dir().unwrap()).unwrap();
        assert!(stale.exists(), "a session in another container is using it");
        drop(held);
        std::fs::remove_dir(state_dir().unwrap()).unwrap();
        assert!(!stale.exists(), "leftovers of a crashed program are removed");
        std::fs::remove_dir(other).expect("this one is not ours");
        drop(kept);
        assert!(!dir.join("x").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `arti` allowed a minute for a whole document: over a slow link the list of relays never came.
    #[tokio::test(start_paused = true)]
    async fn a_slow_download_is_not_cut_off() {
        use tokio::io::AsyncWriteExt;
        use tokio_util::compat::TokioAsyncReadCompatExt;
        use tor_netdoc::doc::netstatus::ConsensusFlavor;
        let request = tor_dirclient::request::ConsensusRequest::new(ConsensusFlavor::Microdesc);
        let runtime = tor_rtcompat::PreferredRuntime::current().unwrap();
        for (pause, whole) in [(40, true), (70, false)] {
            let (ours, mut theirs) = tokio::io::duplex(4096);
            let relay = tokio::spawn(async move {
                theirs.write_all(b"HTTP/1.0 200 OK\r\n\r\n").await.unwrap();
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_secs(pause)).await;
                    let _ = theirs.write_all(&[b'x'; 1000]).await;
                }
            });
            let mut ours = ours.compat();
            let got = tor_dirclient::send_request(&runtime, &request, &mut ours, None).await;
            assert_eq!(got.is_ok_and(|reply| reply.output_unchecked().len() == 4000), whole);
            relay.abort();
        }
    }

    #[tokio::test]
    async fn without_a_network_nothing_can_be_dialled() {
        let tor = Tor::new(None, Zeroizing::new([1; 32]), Rules::default(), Entries::default());
        assert_eq!(*tor.state().borrow(), State::Off);
        let failed = tor.dial(&[1; 32], None).await.map(|_| ()).unwrap_err();
        assert_eq!(failed.kind(), io::ErrorKind::NetworkUnreachable);
    }
}
