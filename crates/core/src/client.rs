//! The client: everything the interface needs, and the background tasks. It does not depend on the system or on windows.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use msgr_guard::Secret;
use msgr_net::crypto::{Key, h384, random};
use msgr_net::net::{Net, State, Step};
use msgr_net::pass;
use msgr_net::text::{decode_link, encode_link};
use msgr_net::tor::{Rules, Tor, state_dir};
use tokio::sync::{Notify, Semaphore, broadcast};
use zeroize::Zeroizing;

use crate::content::{
    AFFAIR, Body as Wire, Content, MAX_POINTS, MessageId, NAME, PROFILE, STORY, TIMER, WATCHED,
    blank, unseen, unsigned,
};
use crate::db::{self, Db, DbError, Tx};
use crate::envelope::{Assembly, Queue, fragments};
use crate::errand::Errands;
use crate::handshake::Prekey;
use crate::identity::{Fingerprint, Identity, Seed, safety_code};
use crate::inbox::After;
use crate::invite::Invite;
use crate::model::{
    self as m, About, Attached, Body, Card, Channel, Checklist, Contact, Corner, Download, Draft,
    Face, Fading, Group, Inbox, Kind, Later, Mailbox, Message, MessageStatus, Outgoing, Payload,
    Place, Quote, Settings, Spot, Stage, Standing, Upload,
};
use crate::nearby::{Neighbour, PeerId};
use crate::network::{Peer, To};
use crate::offline::Hash;
use crate::places::Book;
use crate::styled::Styled;
use crate::{
    Error, attachments, audience, backup, blocked, cards, channels, echoes, fading, files, groups,
    inbox, lan, network, offline, outbox, places, reactions, service, stories, tongues,
};

const CHORES: Duration = Duration::from_secs(3600);
const MAX_NAME: usize = 64;
/// How many connections we build at once: this many for letters and as many for polls.
pub(crate) const DIALS: usize = 6;
/// shortcut: when more letters than this come after a newer one, the list of chats shows an older one as the last,
/// remember the newest key when somebody notices.
pub(crate) const OVERTAKEN: usize = 16;
const MAILBOX: &str = "msgrbox:1:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientError {
    Db(DbError),
    /// The words, the link or the file are not recognized.
    BadInput,
    /// There is nothing in the file.
    Empty,
    BadSet,
    /// A file of a language was not the one that is listed.
    BadLanguage,
    /// The site with the languages has answered and gives nothing.
    Refused,
    /// The files for this translation are still on their way.
    Coming,
    /// The letter is in the language of the person, or nobody can tell in which.
    NoLanguage,
    /// The invitation has expired, or the date on the device is wrong.
    Expired,
    /// The exchange was cut off.
    NoNetwork,
    /// The list of the group has come back from a copy, and nobody has looked through it yet.
    Unsure,
    /// Without our own service and without a mailbox there would be nowhere to write to us.
    NoAddress,
    /// There is nobody in the group yet but us.
    EmptyGroup,
    NoBridges,
    OwnInvite,
    TooLarge,
    /// Of what is counted: stories, lists.
    TooMany,
    /// Nobody would be shown the story.
    NoReaders,
    NotFound,
    /// The channel is someone else's.
    ReadOnly,
    /// Nothing is written to somebody whom we have blocked.
    Blocked,
    /// Without a service of our own nobody can take a big file from us, and mailboxes have no room for it.
    NeedsDirect,
    /// The link once opened with this secret named another person.
    Swapped,
    /// The backup is damaged, changed or made by another identity.
    BadBackup,
    Internal,
}

impl ClientError {
    /// For a person, in English. Programs show it through a catalogue of translations.
    pub fn text(self) -> &'static str {
        match self {
            // The text does not give away the swap.
            Self::Db(DbError::WrongPassword | DbError::Erased) => "Wrong password",
            Self::Db(DbError::SamePassword) => {
                "The real password and the duress password must differ"
            }
            Self::Db(DbError::Missing) => "Database not found",
            Self::Db(DbError::Exists) => "Database already exists",
            Self::Db(DbError::Busy) => "Another copy is using this database",
            Self::Db(DbError::Damaged) => "Database is damaged",
            Self::Db(DbError::Version) => "The database was made by another version of the program",
            Self::Db(DbError::LongName) => {
                "The name of the file or the path to it is too long: choose a shorter one"
            }
            Self::Db(DbError::Full) => "There is no room left on the disk",
            Self::Db(DbError::Denied) => "There is no permission to read or write here",
            Self::Db(DbError::Io) => "Disk error",
            Self::BadInput => "Not recognized",
            Self::Empty => "The file is empty",
            Self::BadSet => "This is not a set of stickers, or the file is damaged",
            Self::BadLanguage => "The file of the language came damaged and is downloaded again",
            Self::Refused => "The site does not give this language now. It will be asked again",
            Self::Coming => "The language is still being downloaded",
            Self::NoLanguage => {
                "This letter is in your language already, or its language cannot be told"
            }
            Self::Expired => "The invitation has expired, or this device has a wrong date",
            Self::NoNetwork => "The exchange was interrupted",
            Self::NoAddress => "This needs a mailbox: add its link first",
            Self::EmptyGroup => {
                "Nobody is in the group yet: wait until someone accepts the invitation"
            }
            Self::Unsure => {
                "The group came back from a backup: look through its members and confirm the list first"
            }
            Self::NoBridges => "Add bridges first",
            Self::OwnInvite => "This is your own invitation",
            Self::TooLarge => "Too large",
            Self::TooMany => "There are too many already",
            Self::Blocked => "You have blocked this person",
            Self::NoReaders => "Nobody would see it: choose who is shown your stories",
            Self::NotFound => "Not found",
            Self::ReadOnly => "Only the owner can write here",
            Self::Swapped => {
                "This invitation belongs to somebody else: the link you opened before may have been replaced on the way. Delete that contact and try again"
            }
            Self::NeedsDirect => {
                "A big file goes only directly: receiving without a mailbox must be on until it arrives"
            }
            Self::BadBackup => {
                "The backup did not open: the words are of another identity, or the file was changed"
            }
            Self::Internal => "Internal error",
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

impl std::error::Error for ClientError {}

impl From<msgr_pack::Bad> for ClientError {
    fn from(bad: msgr_pack::Bad) -> Self {
        match bad {
            msgr_pack::Bad::Input => Self::BadInput,
            msgr_pack::Bad::TooLarge => Self::TooLarge,
        }
    }
}

impl From<DbError> for ClientError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<Error> for ClientError {
    fn from(e: Error) -> Self {
        match e {
            Error::Format => Self::BadInput,
            Error::Limit => Self::TooLarge,
            _ => Self::Internal,
        }
    }
}

pub type Result<T> = std::result::Result<T, ClientError>;

/// What has changed. The interface rereads the details itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Contacts,
    Messages(u32),
    Status,
    /// Ours or theirs, and the lists of those who are shown ours.
    Stories,
    /// Those that are downloaded for translation.
    Languages,
}

#[derive(Clone)]
pub struct Options {
    /// The network. `None` is Tor, its state lives in memory.
    pub net: Option<Net>,
    /// The first pause after a failed call, after that twice as long.
    pub pause: Duration,
    /// The port of the beacon in the local network.
    pub lan_port: u16,
    /// How a contact is shown who has no name yet, by their number: the core does not know the language of the person.
    pub nameless: fn(u32) -> String,
}

impl Default for Options {
    fn default() -> Self {
        let net = Net::lab();
        let pause =
            if net.is_some() { Duration::from_millis(100) } else { Duration::from_secs(15) };
        Self { net, pause, lan_port: 27_183, nameless: |id| format!("? {id}") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub net: State,
    /// Our mailbox answers; `None`: there is none, or there is no connection.
    pub mailbox: Option<bool>,
    pub waiting: usize,
    pub offline: bool,
    /// There is no connection of our own, but replies come through people nearby.
    pub carried: bool,
    /// People nearby may use our internet.
    pub share: bool,
    /// How many devices nearby take part in the exchange without internet.
    pub nearby: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactView {
    pub id: u32,
    pub name: String,
    pub confirmed: bool,
    pub verified: bool,
    /// The invitation was not answered in time.
    pub expired: bool,
    pub unread: u32,
    /// Connected to us now.
    pub online: bool,
    /// The name of another contact with the same identity: the peer restored from the seed.
    pub same_as: Option<String>,
    /// The group through whose leader we got acquainted: until the code is compared, only the leader can be trusted.
    pub via: Option<String>,
    pub pinned: bool,
    /// The chat is hidden, and visible now only because its password was given.
    pub hidden: bool,
    /// Nothing from them is shown, here or in a group.
    pub blocked: bool,
    /// What they say about themselves.
    pub about: String,
    /// What they call themselves, if it is not the name they are shown under.
    pub calls: Option<String>,
    pub photo: Option<Face>,
}

/// Which chat and which message a letter belongs to.
pub(crate) struct Mark {
    pub chat: u32,
    pub message: Option<u64>,
    pub upload: Option<u64>,
    pub id: MessageId,
    pub time_ms: u64,
}

#[derive(Default)]
pub(crate) struct Live {
    /// The send queue: record number, time, whether a copy is already accepted. The truth is in the database.
    pub outbox: BTreeMap<u64, outbox::Meta>,
    /// The number of the newest letter that we have for others, our own or carried: the neighbours are to hear of both
    /// equally soon, or their haste would tell whose letter it is.
    pub newest: u64,
    /// Contacts to whom it is time to send acknowledgements.
    pub acks: HashSet<u32>,
    /// A new queue or download appeared: what was taken for carrying could turn out to be ours.
    pub recheck: bool,
    pub active: Vec<u32>,
    /// The groups could not be put in order: a list that is not given out yet may be the only sign of it.
    pub untended: bool,
    /// When we, the leader, took over the epoch of a member: each time all the others get the list anew.
    pub caught_up: HashMap<u32, Instant>,
    /// The time of the last content sent.
    pub written_ms: u64,
    /// Our name for the people nearby, and those we have heard.
    pub name: Option<(PeerId, Instant, u64)>,
    pub near: HashMap<PeerId, Neighbour>,
    pub nearby: usize,
    /// How many long waits each contact has begun at our service, `true` for the steps of a handshake.
    pub waits: HashMap<(u32, bool), u64>,
    /// Conversations over Wi-Fi there have been, by the name of the network interface.
    pub talks: HashMap<String, u64>,
    /// How many bytes of other people's letters could be taken, and when that was.
    pub room: Option<(usize, Instant)>,
    /// Receipts for a contact are not named to neighbours until the second moment, and that is never
    /// put off beyond the first.
    pub hush: HashMap<u32, (Instant, Instant)>,
    pub peers: HashMap<u32, Peer>,
    /// What each mailbox of ours has called its present start.
    pub born: HashMap<msgr_net::net::Onion, msgr_net::store::Born>,
    /// Mailboxes that did not answer: how many times in a row, and until when we leave them alone.
    pub mail: HashMap<msgr_net::net::Onion, (u32, Instant)>,
    /// The same for those we have come to for a story, by a way of its own.
    pub mail_apart: HashMap<msgr_net::net::Onion, (u32, Instant)>,
    /// Contacts that have just come online.
    pub arrived: HashSet<u32>,
    /// Addresses and queues from the database; `None`: they changed and have not been reread yet.
    pub book: Option<Arc<Book>>,
    /// Chunks of files that have arrived but are not in the database yet.
    pub arriving: HashMap<u64, usize>,
    pub drops: Vec<Unwanted>,
    pub heard: echoes::Heard,
    /// How many chunks of each upload its reader already has.
    pub given: HashMap<u64, u16>,
    /// Hashes of the encrypted chunks of each upload, for the exchange with people nearby.
    pub chunks: HashMap<u64, Arc<[Hash]>>,
    /// Stickers of others whose every frame has been decoded once.
    pub proved: HashSet<u64>,
    /// Hidden chats whose password was given: they are visible until leaving the screen.
    pub revealed: HashSet<u32>,
    /// How many times the program has left the screen.
    pub veils: u64,
    /// How many times a reread of the book was asked for.
    pub changes: u64,
    /// No network of our own: it cannot be reached.
    pub cut: bool,
    pub mailbox: Option<bool>,
}

/// A file that nobody needs from the mailboxes any more, and where it may lie.
pub(crate) struct Unwanted {
    pub boxes: Vec<(To, bool)>,
    pub key: Key,
    pub at: Instant,
    /// A piece that was on its way and lands after this takes the place of the whole file again, and the order itself may not
    /// get its turn among the calls: so it is given twice.
    pub again: bool,
}

impl Live {
    /// Not more often than once an hour: a member could make us give out list after list. Counted once it is written.
    pub fn may_catch_up(&self, group: u32, after: &mut After) -> bool {
        let hour = Duration::from_secs(3600);
        let may = self.caught_up.get(&group).is_none_or(|at| at.elapsed() >= hour);
        if may {
            after.caught_up.push(group);
        }
        may
    }

    pub fn peer(&mut self, contact: u32) -> &mut Peer {
        self.peers.entry(contact).or_default()
    }
}

pub struct Client {
    pub(crate) db: Db,
    pub(crate) identity: Identity,
    pub(crate) options: Options,
    pub(crate) net: Net,
    pub(crate) dials: Semaphore,
    /// For letters to those who are here: a call to somebody away may take a minute, and they would stand behind it.
    pub(crate) near: Semaphore,
    pub(crate) polls: Semaphore,
    live: Mutex<Live>,
    events: broadcast::Sender<Event>,
    pub(crate) wake: Notify,
    /// A letter appeared that is already aging.
    pub(crate) aging: Notify,
    /// The readers of our channels have said something, and we have something to say in those of others: see `echoes`.
    pub(crate) heeds: Notify,
    pub(crate) said: Notify,
    /// Somebody waits to be let into a group of ours.
    pub(crate) coming: Notify,
    pub(crate) errands: Arc<Errands>,
    /// One portion from the people nearby at a time.
    pub(crate) taking: Mutex<()>,
    pub(crate) translator: tongues::Translator,
}

pub(crate) fn now_ms() -> u64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn today() -> u32 {
    u32::try_from(now_ms() / 86_400_000).unwrap_or(u32::MAX)
}

pub(crate) fn now_secs() -> u32 {
    u32::try_from(now_ms() / 1000).unwrap_or(u32::MAX)
}

/// The identity that the duress password opens.
pub(crate) fn stand_in(t: &mut Tx<'_>, quiet: bool) -> std::result::Result<(), DbError> {
    // It knows no bridges, and the real one could not go to Tor directly: so it has no network.
    let rules = Rules { only_bridges: quiet, ..Rules::default() };
    begin(t, &Seed::generate()?, rules)
}

/// The records without which there is nothing to open.
fn begin(t: &mut Tx<'_>, seed: &Seed, rules: Rules) -> std::result::Result<(), DbError> {
    seed.with(|seed| t.put(m::SEED, seed))?;
    t.put(m::SETTINGS, &Settings::new(rules)?)
}

/// A full disk must let those in who only read: what is out of date is thrown away another time.
fn spare<T, E: Into<ClientError>>(done: std::result::Result<T, E>) -> Result<()> {
    match done.map_err(Into::into) {
        Ok(_) | Err(ClientError::Db(DbError::Full)) => Ok(()),
        Err(e) => Err(e),
    }
}

impl Client {
    pub fn create(path: &Path, password: &str, seed: &Seed, options: Options) -> Result<Self> {
        let db = Db::create(path, password, stand_in, |t| begin(t, seed, Rules::default()))?;
        Self::load(db, options)
    }

    /// A new database, empty or from the backup `copy`, in the place of the one that may be there. That one
    /// is set aside as `.oldN`, and only when the new one is ready.
    pub fn replace(
        path: &Path,
        password: &str,
        seed: &Seed,
        copy: Option<&Path>,
        options: Options,
    ) -> Result<Self> {
        let db = match copy {
            Some(from) => {
                backup::read(from, seed, |first| Db::create_over(path, password, stand_in, first))?
            }
            None => {
                Db::create_over(path, password, stand_in, |t| begin(t, seed, Rules::default()))?
            }
        };
        Self::load(db, options)
    }

    pub fn open(path: &Path, password: &str, options: Options) -> Result<Self> {
        Self::load(Db::open(path, password, stand_in)?, options)
    }

    /// Deletes an account from this device for good, together with the databases that were set aside. Nobody may have it open.
    pub fn destroy(path: &Path) -> Result<()> {
        Ok(db::destroy(path)?)
    }

    /// Logged in with the duress password: the previous database is gone, and it is time to forget everything the program
    /// remembers about it.
    pub fn replaced(&self) -> bool {
        self.db.replaced
    }

    pub(crate) fn load(db: Db, options: Options) -> Result<Self> {
        let settings: Settings = db.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
        let identity = Identity::from_seed(&Seed::stored(&db)?)?;
        spare(db.write(|t| files::sweep(t, false)))?;
        let net = if let Some(net) = options.net.clone() {
            net
        } else {
            let label = [&b"msgr/v2/entries"[..], &settings.addresses.device];
            let seed = identity.derive(&label)?;
            let kept = db.get(m::ENTRIES)?.unwrap_or_default();
            Net::Tor(Tor::new(state_dir(), seed, settings.rules.clone(), kept))
        };
        let client = Self {
            identity,
            db,
            options,
            net,
            dials: Semaphore::new(DIALS),
            near: Semaphore::new(DIALS),
            polls: Semaphore::new(DIALS),
            // The previous run could have been cut off between receiving and rechecking.
            live: Mutex::new(Live { recheck: true, ..Live::default() }),
            events: broadcast::Sender::new(256),
            wake: Notify::new(),
            aging: Notify::new(),
            heeds: Notify::new(),
            said: Notify::new(),
            coming: Notify::new(),
            taking: Mutex::default(),
            translator: tongues::Translator::default(),
            errands: Arc::default(),
        };
        client.errands.set_on(settings.offline);
        {
            let mut live = client.live();
            live.born = client.db.get::<Vec<_>>(m::BORN)?.unwrap_or_default().into_iter().collect();
            for (key, item) in client.db.scan::<Outgoing>(&m::outbox())? {
                live.newest = m::seq_of(&key);
                live.outbox.insert(m::seq_of(&key), outbox::Meta::of(&item));
            }
        }
        client.tidy()?;
        Ok(client)
    }

    /// Throws away everything whose term is over.
    fn tidy(&self) -> Result<()> {
        spare(inbox::forget_old(self))?;
        spare(reactions::forget_old(self))?;
        spare(offline::forget_old(&self.db))?;
        spare(stories::sweep(self))?;
        let uploads = self.db.scan::<Upload>(&m::uploads())?;
        // Also those that the disk refused to take when their turn came.
        let owed = self.db.scan::<Contact>(&m::contacts())?.into_iter().map(|(_, c)| c);
        let owed: Vec<u32> = owed.filter(|c| !c.acks.is_empty()).map(|c| c.id).collect();
        let mut live = self.live();
        live.acks.extend(owed);
        live.given.retain(|id, _| uploads.iter().any(|(_, u)| u.id == *id));
        live.chunks.retain(|id, _| uploads.iter().any(|(_, u)| u.id == *id));
        drop(live);
        spare(outbox::expire(self))
    }

    pub(crate) fn live(&self) -> MutexGuard<'_, Live> {
        // A panic under the lock is impossible by the rules of the project, but there is no reason to crash because of it.
        self.live.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub(crate) fn settings(&self) -> Result<Settings> {
        Ok(self.db.get(m::SETTINGS)?.ok_or(DbError::Damaged)?)
    }

    /// Changes the settings in one transaction: a parallel edit is not lost.
    pub(crate) fn change_settings<T>(
        &self,
        f: impl FnOnce(&mut Settings) -> Result<T>,
    ) -> Result<T> {
        self.db.write(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
            let out = f(&mut s)?;
            t.put(m::SETTINGS, &s)?;
            Ok(out)
        })
    }

    // --- identity ---

    pub fn words(&self, password: &str) -> Result<Zeroizing<String>> {
        self.db.check_password(password)?;
        Ok(Seed::stored(&self.db)?.words()?)
    }

    pub fn check_password(&self, password: &str) -> Result<()> {
        Ok(self.db.check_password(password)?)
    }

    pub fn change_password(&self, old: &str, new: &str) -> Result<()> {
        Ok(self.db.change_password(old, new)?)
    }

    /// A password that, instead of logging in, erases the database and opens a new identity. `None` removes it.
    pub fn set_duress(&self, password: &str, duress: Option<&str>) -> Result<()> {
        // The setting as it is in the same transaction: it may be changing right now.
        let quiet =
            |t: &Tx<'_>| Ok(t.get::<Settings>(m::SETTINGS)?.is_some_and(|s| s.rules.only_bridges));
        Ok(self.db.set_second(password, duress, quiet)?)
    }

    pub fn has_duress(&self) -> Result<bool> {
        Ok(self.db.has_second()?)
    }

    // --- the covered screen of a program that goes on running ---

    /// Somebody has given the duress password or PIN meanwhile: this one has to be closed.
    pub fn is_erased(&self) -> bool {
        self.db.is_erased()
    }

    /// What was typed there: the password or the PIN. After five mistakes in a row only the password helps.
    pub fn check_screen(&self, typed: &str) -> Result<()> {
        // A database that has been erased has no settings any more, and says so itself. Unsure means quiet.
        let quiet = self.settings().map_or(true, |s| s.rules.only_bridges);
        Ok(self.db.check_screen(typed, quiet)?)
    }

    /// Erases everything when it is given instead of the PIN, as the duress password does. Goes when the PIN goes.
    pub fn set_duress_pin(&self, password: &str, pin: Option<&str>) -> Result<()> {
        Ok(self.db.set_duress_pin(password, pin)?)
    }

    pub fn has_duress_pin(&self) -> Result<bool> {
        Ok(self.db.has_duress_pin()?)
    }

    /// A few digits, fewer than a password has. `None` removes them.
    pub fn set_pin(&self, password: &str, pin: Option<&str>) -> Result<()> {
        Ok(self.db.set_pin(password, pin)?)
    }

    pub fn has_pin(&self) -> Result<bool> {
        Ok(self.db.has_pin()?)
    }

    /// The PIN would be taken right now.
    pub fn takes_pin(&self) -> Result<bool> {
        Ok(self.db.takes_pin()?)
    }

    /// With the password the person lets the fingerprint, or what the system has in its place, uncover the screen.
    pub fn set_finger(&self, password: Option<&str>) -> Result<()> {
        Ok(self.db.set_finger(password)?)
    }

    pub fn takes_finger(&self) -> Result<bool> {
        Ok(self.db.takes_finger()?)
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.identity.fingerprint()
    }

    // --- network ---

    pub fn rules(&self) -> Result<Rules> {
        Ok(self.settings()?.rules)
    }

    /// Our own bridges and countries not to go through. Takes effect at once.
    pub fn set_rules(&self, rules: Rules) -> Result<()> {
        self.change_network(Some(rules), None)
    }

    /// Builds the connection with Tor anew.
    pub fn reconnect(&self) {
        self.net.restart();
    }

    /// The person has opened the program or is writing: the next try to enter Tor may be minutes away and need not wait.
    pub fn hasten(&self) {
        self.net.hasten();
    }

    /// What has happened to the network since the start, oldest first, with the time in milliseconds.
    pub fn journal(&self) -> Vec<(u64, Step)> {
        let all = self.net.journal();
        let line = |(at, step): &(SystemTime, Step)| {
            let ms = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
            (ms.try_into().unwrap_or(u64::MAX), step.clone())
        };
        all.borrow().iter().map(line).collect()
    }

    /// The link to our mailbox, if there is one, and whether we keep our own service.
    pub fn addresses(&self) -> Result<(Option<Zeroizing<String>>, bool)> {
        let s = self.settings()?;
        let link =
            |b: Mailbox| encode_link(MAILBOX, Zeroizing::new([&b.at[..], &b.pass[..]].concat()));
        Ok((s.mailbox.map(link), s.direct))
    }

    /// The mailbox: `None` removes it. `direct` is whether to keep our own service: without it letters wait only in the
    /// mailbox, but the phone does not have to be online. The peers learn about the change by themselves.
    pub fn set_addresses(&self, mailbox: Option<&str>, direct: bool) -> Result<()> {
        self.change_network(None, Some((mailbox, direct)))
    }

    /// `set_rules` and `set_addresses` at once: both are saved or neither is.
    pub fn set_network(&self, rules: Rules, mailbox: Option<&str>, direct: bool) -> Result<()> {
        self.change_network(Some(rules), Some((mailbox, direct)))
    }

    fn change_network(
        &self,
        rules: Option<Rules>,
        addresses: Option<(Option<&str>, bool)>,
    ) -> Result<()> {
        if rules.as_ref().is_some_and(msgr_net::tor::no_way) {
            return Err(ClientError::NoBridges);
        }
        let read = |(mailbox, direct): (Option<&str>, bool)| {
            let mailbox = mailbox.filter(|text| !text.trim().is_empty());
            let mailbox = mailbox.map(read_mailbox).transpose()?;
            if mailbox.is_none() && !direct {
                return Err(ClientError::NoAddress);
            }
            Ok((mailbox, direct))
        };
        let addresses = addresses.map(read).transpose()?;
        let mut was = None;
        let moved = self.db.write(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
            let mut moved = false;
            if let Some((mailbox, direct)) = addresses {
                let alone = s.direct && !direct;
                // The one in use may stay: with it over, the direct address could not be turned on.
                let new = |new: &&Mailbox| alone || s.mailbox.as_ref() != Some(*new);
                if let Some(new) = mailbox.as_ref().filter(new)
                    && pass::terms(&new.pass)?.until < today()
                {
                    return Err(ClientError::Expired);
                }
                // A mailbox has no room for a big file, and whoever is taking it would come to nobody.
                if alone && attachments::big_ones_go(t)? {
                    return Err(ClientError::NeedsDirect);
                }
                let another = s.mailbox != mailbox;
                moved = another || s.direct != direct;
                if moved {
                    places::change(&mut s, mailbox, direct);
                }
                // Not after the commit: the new one may have answered by then.
                if another {
                    was = self.live().mailbox.take();
                    stories::again(t)?;
                }
            }
            if let Some(rules) = &rules {
                s.rules = rules.clone();
                t.hush(rules.only_bridges)?;
            }
            t.put(m::SETTINGS, &s)?;
            Ok::<_, ClientError>(moved)
        });
        if moved.is_err() {
            // The former one is still in use.
            let mut live = self.live();
            live.mailbox = live.mailbox.or(was);
        }
        let moved = moved?;
        if let Some(rules) = rules {
            self.net.set_rules(rules);
        }
        if moved {
            {
                // We will not look into the previous mailbox anymore, and letters could be lying in it.
                let live = &mut *self.live();
                let contacts: HashSet<u32> = live.outbox.values().map(|i| i.contact).collect();
                contacts.into_iter().for_each(|id| outbox::together(live, id, true));
            }
            self.reread();
            self.emit(Event::Status);
            // It is done already; whoever could not be told now will be within the hour.
            let _ = places::renew(self, today());
        }
        Ok(())
    }

    pub(crate) fn set_mailbox_works(&self, works: Option<bool>) {
        if std::mem::replace(&mut self.live().mailbox, works) != works {
            self.emit(Event::Status);
            // Without it we ask everybody ourselves.
            self.wake.notify_waiters();
        }
    }

    pub fn status(&self) -> Status {
        let offline = self.offline().unwrap_or(false);
        let share = self.share().is_ok_and(|s| s.on);
        let net = *self.net.state().borrow();
        // A letter that waits in a hidden chat would give the chat away.
        let shelf = self.shelf().ok();
        let waiting = self.unsent(|chat| shelf.as_ref().is_some_and(|shelf| !shelf.veiled(chat)));
        let live = self.live();
        Status {
            net,
            mailbox: live.mailbox,
            waiting,
            offline,
            carried: offline && live.cut && self.errands.alive(),
            share,
            // A conversation may end just after the exchange has been turned off.
            nearby: if offline { live.nearby } else { 0 },
        }
    }

    /// Whether anything still waits to be sent, in the hidden chats too. Not for the screen: it would give them away.
    pub fn is_busy(&self) -> bool {
        self.unsent(|_| true) > 0
    }

    fn unsent(&self, shown: impl Fn(u32) -> bool) -> usize {
        // Before the records and after them: what is being placed or added right now changes them first.
        let going = || {
            let live = self.live();
            let unsent =
                live.outbox.values().filter(|i| (!i.placed || i.settling) && shown(i.chat));
            unsent.filter_map(|i| i.message).collect::<Vec<_>>()
        };
        let before = going();
        // Letters to group members we have not got acquainted with yet.
        let later = self.db.scan::<Later>(&m::later_all()).unwrap_or_default();
        let later = later.iter().filter(|(_, l)| shown(l.group)).map(|(key, _)| m::seq_of(key));
        // The letter about the file is already in the mailbox, but the chunks are not yet.
        let files = self.db.scan::<Upload>(&m::uploads()).unwrap_or_default();
        let files = files.iter().filter(|(_, u)| u.owes && shown(u.chat)).map(|(_, u)| u.message);
        before.into_iter().chain(going()).chain(later).chain(files).collect::<HashSet<_>>().len()
    }

    /// Waits for a change of settings, but no longer than `at_most`.
    pub async fn woken(&self, at_most: Duration) {
        let _ = tokio::time::timeout(at_most, self.wake.notified()).await;
    }

    /// The open chat: we look for its people before the others.
    pub fn set_active(&self, chat: Option<u32>) {
        let people = chat.and_then(|id| groups::people(self, id).ok()).unwrap_or_default();
        if chat.is_some() {
            self.hurry(people.iter().copied());
        }
        self.live().active = people;
        self.translator.rest();
        // Not in `mark_read`: a console left alone marks everything it prints.
        if let Some(id) = chat {
            self.wish_again(id);
            let _ = self.db.write::<_, DbError>(|t| t.del(&m::unasked(id)));
        }
    }

    // --- contacts ---

    /// Without a name the contact is shown under the one they give themselves.
    pub fn invite(&self, name: &str) -> Result<(u32, Zeroizing<String>)> {
        let prekey = Prekey::inviter(&self.identity, now_secs())?;
        let (c, invite) = self.db.write(|t| self.invited(t, name, prekey))?;
        self.emit(Event::Contacts);
        self.reread();
        Ok((c.id, invite.encode()))
    }

    pub(crate) fn invited(
        &self,
        t: &mut Tx<'_>,
        name: &str,
        prekey: Prekey,
    ) -> Result<(Contact, Invite)> {
        let first = fragments(1, &prekey.public)?;
        let mut s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
        let writer = new_writer()?;
        let place = s.invite_place(&self.identity, writer)?;
        t.put(m::SETTINGS, &s)?;
        let invite = Invite::new(self.fingerprint(), today(), place)?;
        let queues = Invite::queues(&invite.secret)?;
        let stage = Stage::Invited { secret: invite.secret.clone(), prekey, answered: None };
        let mut c = new_contact(t, name, stage, queues.to_inviter)?;
        (c.writer, c.by_door, c.knows) = (writer, true, Some(s.addresses.number));
        c.door = s.addresses.door.filter(|_| s.direct);
        c.save(t)?;
        self.enqueue_handshake(t, c.id, &queues.from_inviter, first)?;
        Ok((c, invite))
    }

    /// Without a name the contact is shown under the one they give themselves.
    pub fn join(&self, link: &str, name: &str) -> Result<u32> {
        // The live code could have been read by an outside scanner too: the invitation in it is an ordinary one.
        let link = link.split('#').next().unwrap_or_default();
        let invite = Invite::decode(link).map_err(|_| ClientError::BadInput)?;
        if invite.inviter == self.fingerprint() {
            return Err(ClientError::OwnInvite);
        }
        let id = self.db.write(|t| {
            let used = used(t, &invite)?;
            if let Some(id) = t.get::<u32>(&used)? {
                let kept = |c: &Contact| c.hidden && c.peer == Some(invite.inviter);
                if self.shelf()?.veiled(id) {
                    // Of a hidden chat not a word: the link does the same as if the chat had been deleted.
                    t.del(&used)?;
                } else if let Some(mut c) = Contact::load(t, id)?.filter(kept) {
                    // Deleted and kept only for a group: now they are here for their own sake.
                    (c.hidden, c.dropped, c.via) = (false, false, None);
                    if !blank(name) {
                        c.name = clean_name(name)?;
                    }
                    c.save(t)?;
                }
            }
            self.joined(t, &invite, name)
        })?;
        let id = id.id;
        // The reply could have come from a neighbor before the person pasted the link.
        self.live().recheck = true;
        // The contact is there already: what fails here is tried again by `tidy`.
        let _ = self.recheck_carried();
        self.emit(Event::Contacts);
        self.emit(Event::Stories);
        self.reread();
        self.hurry([id]);
        Ok(id)
    }

    pub(crate) fn joined(&self, t: &mut Tx<'_>, invite: &Invite, name: &str) -> Result<Contact> {
        // The link was pasted a second time: there is already a contact for it.
        let used = used(t, invite)?;
        if let Some(id) = t.get::<u32>(&used)?
            && let Some(c) = Contact::load(t, id)?
        {
            // Whoever replaced the link on the way kept its secret. The code on the screen must not vouch for them.
            return if c.peer == Some(invite.inviter) { Ok(c) } else { Err(ClientError::Swapped) };
        }
        if invite.late(today()) {
            return Err(ClientError::Expired);
        }
        let (secret, inviter) = (invite.secret.clone(), invite.inviter);
        let stage = Stage::Joining { secret, inviter, pending: None };
        let queues = Invite::queues(&invite.secret)?;
        let mut c = new_contact(t, name, stage, queues.from_inviter)?;
        (c.peer, c.place) = (Some(invite.inviter), invite.place.clone());
        // Its term runs from the day it was made, not from the day it was pasted.
        c.created_day = c.created_day.min(invite.day);
        c.save(t)?;
        t.put(&used, &c.id)?;
        Ok(c)
    }

    pub(crate) fn title(&self, c: &Contact) -> String {
        if c.name.is_empty() { (self.options.nameless)(c.id) } else { c.name.clone() }
    }

    pub fn contacts(&self) -> Result<Vec<ContactView>> {
        // Before the contacts: a hidden one that is being deleted must not be found without its mark.
        let shelf = self.shelf()?;
        let all = self.db.scan::<Contact>(&m::contacts())?.into_iter().map(|(_, c)| c);
        let all: Vec<Contact> = all.filter(|c| !c.hidden && !shelf.veiled(c.id)).collect();
        let twin = |c: &Contact| {
            let other = all.iter().find(|o| o.id < c.id && o.peer.is_some() && o.peer == c.peer);
            other.map(|o| self.title(o))
        };
        // A hidden group is not given away here either.
        let via = |c: &Contact| match c.via.filter(|g| !shelf.veiled(*g)) {
            // One we have deleted stays for those it still concerns, without its name.
            Some(g) => {
                let g = self.db.get::<Group>(&m::group(g))?;
                Ok(g.filter(|g| g.shown && !groups::waits(g)).map(|g| g.name))
            }
            None => Ok::<_, ClientError>(None),
        };
        let met = all.iter().map(via).collect::<Result<Vec<_>>>()?;
        let blocked: Vec<Fingerprint> = self.db.get(m::BLOCKED)?.unwrap_or_default();
        let live = self.live();
        Ok(all
            .iter()
            .zip(met)
            .map(|(c, via)| ContactView {
                online: self.is_online(&live, c.id),
                id: c.id,
                name: self.title(c),
                confirmed: matches!(c.stage, Stage::Active) || c.restored,
                verified: c.verified,
                expired: inbox::expired(c),
                unread: c.unread,
                same_as: twin(c),
                via,
                pinned: shelf.pinned(c.id),
                hidden: shelf.hidden(c.id),
                blocked: c.peer.is_some_and(|peer| blocked.contains(&peer)),
                about: c.card.about.clone(),
                calls: Some(&c.card.name).filter(|n| !n.is_empty() && **n != c.name).cloned(),
                photo: c.card.photo,
            })
            .collect())
    }

    fn change_contact(&self, id: u32, f: impl FnOnce(&mut Contact)) -> Result<()> {
        self.db.write(|t| {
            let mut c = Contact::load(t, id)?.ok_or(ClientError::NotFound)?;
            f(&mut c);
            Ok::<_, ClientError>(c.save(t)?)
        })?;
        self.emit(Event::Contacts);
        Ok(())
    }

    pub fn rename(&self, id: u32, name: &str) -> Result<()> {
        self.shown(id)?;
        let name = clean_name(name)?;
        // The words that stand in for a name are not one: their own could never come in its place.
        let same = |c: &Contact| c.name.is_empty() && name == (self.options.nameless)(id);
        self.change_contact(id, |c| {
            // Deleted meanwhile and kept only for a group: the name went with the chat.
            if !c.hidden && !same(c) {
                c.name = name.clone()
            }
        })
    }

    /// The code for comparison; `None` while the contact is not confirmed.
    pub fn safety_code(&self, id: u32) -> Result<Option<String>> {
        self.shown(id)?;
        let c: Contact = self.db.get(&m::contact(id))?.ok_or(ClientError::NotFound)?;
        let peer = c.peer.filter(|_| matches!(c.stage, Stage::Active) || c.restored);
        Ok(peer.map(|p| safety_code(&self.fingerprint(), &p)))
    }

    /// What is verified is the identity, not the record: the mark concerns all contacts of this person.
    pub fn set_verified(&self, id: u32, verified: bool) -> Result<()> {
        self.shown(id)?;
        self.verify(id, verified, Vec::new())
    }

    /// `say` goes to them together with the mark.
    pub(crate) fn verify(&self, id: u32, verified: bool, say: Vec<Wire>) -> Result<()> {
        let gone = self.db.write(|t| {
            self.enqueue(t, id, say)?;
            let (mut gone, peer) =
                (Vec::new(), Contact::load(t, id)?.ok_or(ClientError::NotFound)?.peer);
            for (_, mut c) in t.scan::<Contact>(&m::contacts())? {
                if c.id == id || c.peer.is_some() && c.peer == peer {
                    c.verified = verified;
                    c.save(t)?;
                    // Somebody met in a group is told about us or is not told any more.
                    gone.extend(cards::tell(self, t, &c)?);
                }
            }
            Ok::<_, ClientError>(gone)
        })?;
        self.live().outbox.retain(|seq, _| !gone.contains(seq));
        self.wake.notify_waiters();
        self.emit(Event::Contacts);
        Ok(())
    }

    /// A group member becomes an ordinary contact: one can write to them personally.
    pub fn show_contact(&self, id: u32) -> Result<()> {
        self.change_contact(id, |c| c.hidden = false)?;
        self.reread();
        // They may have told us of one before the chat was opened.
        self.emit(Event::Stories);
        Ok(())
    }

    /// The person has seen the chat up to and including letter `seen`. What stands below it stays unread, and so
    /// does what came after `newest`, the last to come of all that have been on the screen since the chat was opened. The
    /// others are read too, but only the time of those `shown` now begins: nobody has seen the rest here yet, or it was
    /// a photo that was still loading. A chat without letters is read by zeros: an invitation has a badge too. The largest
    /// number means all of it.
    pub fn mark_read(&self, chat: u32, seen: u64, newest: u64, shown: &HashSet<u64>) -> Result<()> {
        self.on_screen(chat, shown.iter().copied());
        let waits = fading::waits(self, chat)?;
        let person = self.db.get::<Contact>(&m::contact(chat))?.map(|c| c.unread);
        let group = self.db.get::<Group>(&m::group(chat))?.map(|g| g.unread);
        let channel = self.db.get::<Channel>(&m::channel(chat))?.map(|c| c.unread);
        if !waits && person.or(group).or(channel).unwrap_or(0) == 0 {
            return Ok(());
        }
        // Together: a letter that began to age and still counts as unread would leave its badge for ever.
        let (started, changed) = self.db.write(|t| {
            let later = below(t, chat, (seen, shown), newest)?;
            let started = waits && fading::read(t, chat, shown, &later)?;
            let below: HashSet<u64> = later.iter().map(|msg| msg.seq).collect();
            let (mut left, mut all) = (0, 0);
            for key in t.keys(&m::unread_in(chat))? {
                all += 1;
                if below.contains(&m::seq_of(&key)) {
                    left += 1;
                } else {
                    t.del(&key)?;
                }
            }
            let mut changed = false;
            let mut now = |unread: &mut u32, left: u32| {
                changed |= std::mem::replace(unread, left) != left;
            };
            if let Some(mut c) = Contact::load(t, chat)? {
                now(&mut c.unread, left);
                c.save(t)?;
            }
            if let Some(mut g) = Group::load(t, chat)? {
                // The invitation counts too, until all is read or it is answered.
                let asked = u32::from(left > 0 && g.unread > all);
                now(&mut g.unread, left + asked);
                g.save(t)?;
            }
            if let Some(mut c) = t.get::<Channel>(&m::channel(chat))? {
                now(&mut c.unread, left);
                t.put(&m::channel(chat), &c)?;
            }
            Ok::<_, ClientError>((started, changed))
        })?;
        // Only then: a window reads the chat again at each event, and a file on its way would never let it rest.
        if started {
            self.aging.notify_one();
            self.emit(Event::Messages(chat));
        }
        if changed {
            self.emit(Event::Contacts);
        }
        Ok(())
    }

    pub(crate) fn moved(&self, t: &Tx<'_>) -> Result<u32> {
        let s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
        Ok(s.addresses.moved)
    }

    /// Removes the contact, the messages and everything waiting to be sent. The former peer knows our address, so we move.
    /// With a member of a shared group only the personal messages disappear: the group needs the connection while both are in
    /// it (`shared_groups`).
    pub fn remove_contact(&self, id: u32) -> Result<()> {
        self.drop_contact(id, false)
    }

    /// Of the `hidden` ones or of those in sight: see `stands`.
    pub(crate) fn drop_contact(&self, id: u32, hidden: bool) -> Result<()> {
        let events = vec![Event::Contacts];
        let mut after = After { events, reread: true, renew: true, ..After::default() };
        self.db.write(|t| {
            self.stands(id, hidden)?;
            let Some(mut c) = Contact::load(t, id)? else { return Ok(()) };
            groups::forget_invitations(t, &c)?;
            // What a group knows them by is deleted as well, unless they have another chat here.
            let same = |x: &Contact| x.id != id && x.peer.is_some() && x.peer == c.peer;
            let all = t.scan::<Contact>(&m::contacts())?.into_iter().map(|(_, x)| x);
            let same: Vec<_> = all.filter(same).collect();
            if same.iter().all(|x| x.hidden) {
                for mut x in same {
                    (x.dropped, x.written) = (true, false);
                    x.save(t)?;
                }
            }
            let group = groups::shared(t, &c)?;
            // The letter that we have left their group still goes to them, and then `retire` erases the contact.
            let parting = |(_, i): &(u64, Outgoing)| outbox::kind(i) == Some(AFFAIR);
            if group.is_none() && !outbox::of(self, t, id)?.iter().any(parting) {
                return self.erase(t, &[id], &mut after);
            }
            // They may be loading what will not come any more.
            let begun = |i: &Outgoing| i.chat == id && i.upload.is_some() && i.sealed_ms != 0;
            for (_, item) in outbox::of(self, t, id)?.into_iter().filter(|(_, i)| begun(i)) {
                if let Some(msg) = t.get::<Message>(&m::message(id, item.message.unwrap_or(0)))? {
                    self.enqueue(t, id, vec![Wire::Enough(msg.id)])?;
                }
            }
            stories::forget(self, t, &c)?;
            after.gone = outbox::cancel(self, t, id, |i| {
                let personal = matches!(outbox::kind(i), Some(TIMER | STORY | WATCHED | PROFILE));
                i.chat == id
                    && (i.message.is_some() || personal || reactions::target_of(i).is_some())
            })?;
            // The photo of their profile stays, and nobody is to know that a story of theirs was being loaded.
            let face = c.card.coming.map(|face| face.blob);
            let ours = |d: &Download| d.chat == id && !d.story && face != Some(d.blob);
            for (_, d) in t.scan::<Download>(&m::downloads())?.iter().filter(|(_, d)| ours(d)) {
                self.refuse(t, d)?;
            }
            // If they write in private after that, they come back where they were and not into the open list.
            let mark = t.get::<Corner>(&m::corner(id))?.and_then(|corner| corner.hidden);
            groups::wipe(t, id)?;
            if mark.is_some() {
                t.put(&m::corner(id), &Corner { hidden: mark, ..Corner::default() })?;
            }
            audience::forget(t, std::slice::from_ref(&c))?;
            // Not the name we gave them: it goes with the chat, also when they have not answered the group yet.
            let entry = group.as_ref().and_then(|g| g.member(&c.peer?));
            c.name = entry.map_or_else(|| c.card.name.clone(), |e| member_name(&e.name));
            (c.hidden, c.dropped, c.unread, c.written) = (true, true, 0, false);
            c.via = c.via.or(group.map(|g| g.id));
            Ok::<_, ClientError>(c.save(t)?)
        })?;
        after.done(self);
        Ok(())
    }

    /// Erases contacts without a trace.
    pub(crate) fn erase(&self, t: &mut Tx<'_>, ids: &[u32], after: &mut After) -> Result<()> {
        let mut parted = Vec::new();
        for id in ids.iter().copied() {
            let Some(mut c) = Contact::load(t, id)? else { continue };
            stories::forget(self, t, &c)?;
            // Before the chat: it still has to learn which pieces of files lie in the mailboxes.
            after.gone.extend(outbox::cancel(self, t, id, |_| true)?);
            groups::wipe(t, id)?;
            cards::forget(t, &mut c)?;
            let who = id.to_be_bytes();
            for prefix in [m::seen_by(&who), m::partials(&who), m::held(id)] {
                for key in t.keys(&prefix)? {
                    t.del(&key)?;
                }
            }
            for (key, used) in t.scan::<u32>(&m::joined_all())? {
                if used == id {
                    t.del(&key)?;
                }
            }
            t.del(&m::contact(id))?;
            parted.push(c);
            after.erased.push(id);
        }
        audience::forget(t, &parted)?;
        let mut s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
        places::part(&mut s, &parted);
        Ok(t.put(m::SETTINGS, &s)?)
    }

    /// Unfinished text: survives a lock and a restart.
    pub fn draft(&self, chat: u32) -> Result<Draft> {
        self.shown(chat)?;
        Ok(self.db.get(&m::draft(chat))?.unwrap_or_default())
    }

    /// What waits in the chat to be sent. For a hidden chat too: it may have been hidden while a recording was being made
    /// ready.
    pub fn attached(&self, chat: u32) -> Result<Option<Attached>> {
        Ok(self.db.get::<Draft>(&m::draft(chat))?.and_then(|d| d.file))
    }

    /// Works for a hidden chat as well: its last words are saved when the app leaves the screen.
    pub fn set_draft(&self, chat: u32, text: impl Into<Styled>) -> Result<()> {
        let text = text.into();
        if self.db.get::<Draft>(&m::draft(chat))?.unwrap_or_default().text == text {
            return Ok(());
        }
        self.db.write(|t| {
            let draft = t.get::<Draft>(&m::draft(chat))?.unwrap_or_default();
            self.put_draft(t, chat, Draft { text, ..draft })
        })
    }

    /// A recording or a file waits in the chat, even while it is still being written. The previous one
    /// is deleted.
    pub fn attach(&self, chat: u32, file: Option<Attached>) -> Result<()> {
        self.db.write(|t| {
            let draft = t.get::<Draft>(&m::draft(chat))?.unwrap_or_default();
            let new = file.as_ref().map(|f| f.blob);
            if let Some(blob) = new {
                files::keep(t, blob, &draft)?;
            }
            if let Some(old) = draft.blob().filter(|old| Some(*old) != new) {
                files::drop_blob(t, old)?;
            }
            self.put_draft(t, chat, Draft { file, ..draft })
        })
    }

    /// A list that is being written, as it is now.
    pub fn draft_list(&self, chat: u32, list: Option<Checklist>) -> Result<()> {
        self.db.write(|t| {
            let draft = t.get::<Draft>(&m::draft(chat))?.unwrap_or_default();
            self.put_draft(t, chat, Draft { list, ..draft })
        })
    }

    /// Whether the recording that waits in the chat goes for one viewing. The mark lives as long as the recording.
    pub fn mark_once(&self, chat: u32, once: bool) -> Result<()> {
        self.db.write(|t| {
            let Some(mut draft) = t.get::<Draft>(&m::draft(chat))? else { return Ok(()) };
            let Some(file) = &mut draft.file else { return Ok(()) };
            file.once = once;
            Ok(t.put(&m::draft(chat), &draft)?)
        })
    }

    pub(crate) fn put_draft(&self, t: &mut Tx<'_>, chat: u32, draft: Draft) -> Result<()> {
        if draft == Draft::default() {
            return Ok(t.del(&m::draft(chat))?);
        }
        // Deleted while the person was typing: a contact or a group may still be there for others.
        let there = chat == stories::OURS
            || Contact::load(t, chat)?.is_some_and(|c| !c.hidden)
            || Group::load(t, chat)?.is_some_and(|g| g.shown)
            || t.has(&m::channel(chat))?;
        if !there {
            return Err(ClientError::NotFound);
        }
        Ok(t.put(&m::draft(chat), &draft)?)
    }

    /// Deletes one letter with its file on this device only. If it has not reached everyone yet, it is
    /// not sent any more, and those who are still loading its file are told that it is over.
    pub fn remove_message(&self, chat: u32, seq: u64) -> Result<()> {
        self.remove_if(chat, seq, |_| true)
    }

    /// The same for what is still on its way. Once it has arrived, there is nothing to cancel, and the letter stays.
    pub fn cancel_sending(&self, chat: u32, seq: u64) -> Result<()> {
        self.remove_if(chat, seq, |msg| msg.outgoing && msg.status != MessageStatus::Delivered)
    }

    fn remove_if(&self, chat: u32, seq: u64, wanted: fn(&Message) -> bool) -> Result<()> {
        let mut after = After::default();
        self.db.write(|t| {
            let msg = t.get::<Message>(&m::message(chat, seq))?;
            let Some(msg) = msg.filter(wanted) else { return Ok(()) };
            if t.get::<Channel>(&m::channel(chat))?.is_some_and(|c| c.seed.is_some()) {
                // The post stays in the journal, and its file with it: new readers still come for them.
                echoes::forget(t, chat, msg.post)?;
                return Ok(t.del(&m::message(chat, seq))?);
            }
            let file = matches!(msg.body, Body::Media { .. });
            let going = msg.outgoing && msg.status != MessageStatus::Delivered;
            // Later nobody will know that our reaction was to a letter that disappears.
            let fades = t.has(&m::fading(chat, seq))?;
            if going || fades {
                // In a group they may also be people we met only recently.
                for c in groups::everyone(t)? {
                    let this = |i: &Outgoing| going && i.message == Some(seq);
                    let told = file
                        && outbox::of(self, t, c.id)?
                            .iter()
                            .any(|(_, i)| this(i) && i.sealed_ms != 0);
                    after.gone.extend(outbox::cancel(self, t, c.id, |i| {
                        this(i)
                            || fades && i.chat == chat && reactions::target_of(i) == Some(msg.tag)
                    })?);
                    if told {
                        self.enqueue(t, c.id, vec![Wire::Enough(msg.id)])?;
                    }
                }
            }
            if let Body::Media { blob, ready: false, .. } = msg.body
                && let Some(d) = t.get::<Download>(&m::download(blob))?
                && Contact::load(t, d.contact)?.is_some()
            {
                self.refuse(t, &d)?;
            }
            fading::erase(t, chat, &msg)
        })?;
        after.events.extend([Event::Messages(chat), Event::Contacts]);
        after.done(self);
        Ok(())
    }

    /// The person does not want this file any more.
    fn refuse(&self, t: &mut Tx<'_>, d: &Download) -> Result<()> {
        self.enqueue(t, d.contact, vec![Wire::Enough(d.id)])?;
        // The letter may come again before they learn of it: a receipt would call the file delivered.
        Ok(t.put(&d.seen, &attachments::never())?)
    }

    // --- messages ---

    /// The last `limit` messages of a contact, group or channel, oldest first.
    pub fn messages(&self, chat: u32, limit: usize) -> Result<Vec<Message>> {
        self.shown(chat)?;
        // Those that came last, in the order of writing: a late letter must not stay behind the edge of the page. A
        // short page holds the last one written as well, so it may be longer than asked for.
        let now = now_ms();
        let least = limit.max(OVERTAKEN + 1);
        // Their times are from the same moment: one that vanishes in between must not look like one that stays.
        let mut all = self.db.view(|v| {
            let fading: HashMap<u64, Fading> = v
                .scan::<Fading>(&m::fading_in(chat))?
                .into_iter()
                .map(|(key, f)| (m::seq_of(&key), f))
                .collect();
            let mut most = least;
            loop {
                let all = v.last::<Message>(&m::messages(chat), most)?;
                let whole = all.len() < most;
                let mut all: Vec<_> = all.into_iter().map(|(_, msg)| msg).collect();
                // The term could have run out while the program was asleep.
                all.retain_mut(|msg| {
                    msg.fading = fading.get(&msg.seq).copied();
                    !msg.fading.is_some_and(|f| f.over(msg, now))
                });
                // A short page would say that there is nothing before it.
                if whole || all.len() >= least {
                    return Ok(all.split_off(all.len().saturating_sub(least)));
                }
                // Thousands in a row may have vanished together.
                most *= 2;
            }
        })?;
        let first = all.len().checked_sub(limit).and_then(|at| all.get(at)).map_or(0, |m| m.seq);
        if self.db.get::<Channel>(&m::channel(chat))?.is_none() {
            in_order(&mut all);
        }
        let mut left = all.len();
        all.retain(|msg| {
            left -= 1;
            left < limit || msg.seq >= first
        });
        self.dress(chat, &mut all, now)?;
        Ok(all)
    }

    /// These letters as they are now, without those that are gone. In the order they came.
    pub fn letters(&self, chat: u32, seqs: impl IntoIterator<Item = u64>) -> Result<Vec<Message>> {
        self.shown(chat)?;
        let (mut all, now) = (Vec::new(), now_ms());
        for seq in seqs {
            let letter = self.db.view(|v| {
                let fading = v.get(&m::fading(chat, seq))?;
                Ok(v.get::<Message>(&m::message(chat, seq))?.map(|msg| Message { fading, ..msg }))
            })?;
            let Some(msg) = letter else { continue };
            if !msg.fading.is_some_and(|f| f.over(&msg, now)) {
                all.push(msg);
            }
        }
        all.sort_by_key(|msg| msg.seq);
        self.dress(chat, &mut all, now)?;
        Ok(all)
    }

    /// What is shown with a letter but does not lie in it.
    fn dress(&self, chat: u32, all: &mut [Message], now: u64) -> Result<()> {
        let me = self.fingerprint();
        let channel = self.db.get::<Channel>(&m::channel(chat))?;
        for msg in all.iter_mut().filter(|m| m.body.is_letter()) {
            if let Some(c) = &channel {
                echoes::of(&self.db, c, msg)?;
            } else {
                msg.reactions = reactions::of(&self.db, chat, &msg.tag, &me)?;
            }
            if let Body::List(list) = &msg.body {
                msg.ticks = reactions::ticks(&self.db, chat, &msg.tag, list.points.len(), &me)?;
            }
            if let Some(to) = &msg.reply {
                msg.quote = self.quote(chat, to, now)?;
            }
            if let Some(about) = &msg.story {
                msg.scene = self.scene(chat, msg.outgoing, &about.id)?;
            }
            if let Body::Media { blob, once: true, ready: true, .. } = msg.body {
                let file = self.db.get::<files::Blob>(&m::blob(blob))?;
                msg.spent = file.is_none_or(|b| b.loose);
            }
            if let Body::Media { blob, ready: false, .. } = msg.body
                && let Some(d) = self.db.get::<Download>(&m::download(blob))?
            {
                self.arrives(msg, &d);
            }
        }
        self.sending(all)?;
        self.name_authors(all)
    }

    fn arrives(&self, msg: &mut Message, d: &Download) {
        let here = d.have.iter().filter(|have| **have).count();
        let here = here + self.live().arriving.get(&d.blob).copied().unwrap_or_default();
        msg.progress = Some((here.min(d.have.len()), d.have.len()));
        msg.held = d.held;
    }

    /// The letters of this chat whose files are on their way or wait for the person, however old. In the order they came.
    pub fn arriving(&self, chat: u32) -> Result<Vec<Message>> {
        let all = self.db.scan::<Download>(&m::downloads())?.into_iter();
        self.letters(chat, all.filter(|(_, d)| d.chat == chat).map(|(_, d)| d.message))
    }

    /// The letter from somebody else that has come last, wherever it stands: see `messages`.
    pub fn newest(&self, chat: u32) -> Result<Option<Message>> {
        self.shown(chat)?;
        // Invited once more: that is the news, and the letters here are old.
        let group = self.db.get::<Group>(&m::group(chat))?;
        if group.is_some_and(|g| g.standing == Standing::Invited) {
            return Ok(None);
        }
        let mut most = OVERTAKEN + 1;
        loop {
            let now = now_ms();
            let (found, whole) = self.db.view(|v| {
                let all = v.last::<Message>(&m::messages(chat), most)?;
                let whole = all.len() < most;
                for (_, mut msg) in all.into_iter().rev() {
                    if msg.outgoing || !msg.body.is_letter() {
                        continue;
                    }
                    // A notification must know that the letter disappears: then it does not show the text.
                    msg.fading = v.get(&m::fading(chat, msg.seq))?;
                    if !msg.fading.is_some_and(|f| f.over(&msg, now)) {
                        return Ok((Some(msg), whole));
                    }
                }
                Ok((None, whole))
            })?;
            if let Some(mut msg) = found {
                self.name_authors([&mut msg])?;
                return Ok(Some(msg));
            }
            if whole {
                return Ok(None);
            }
            // Many lines about who has joined may stand after it.
            most *= 4;
        }
    }

    /// Whether a letter is still here: it may disappear while the person is answering it.
    pub fn is_here(&self, chat: u32, seq: u64) -> Result<bool> {
        self.shown(chat)?;
        let fading: Option<Fading> = self.db.get(&m::fading(chat, seq))?;
        let Some(msg) = self.db.get::<Message>(&m::message(chat, seq))? else { return Ok(false) };
        Ok(!fading.is_some_and(|f| f.over(&msg, now_ms())))
    }

    /// How far our own files have gone, over all the people they are for.
    fn sending(&self, all: &mut [Message]) -> Result<()> {
        let goes = |m: &Message| {
            m.outgoing
                && m.people > 0
                && matches!(m.status, MessageStatus::Waiting | MessageStatus::Sent)
        };
        if !all.iter().any(|m| goes(m) && matches!(m.body, Body::Media { .. })) {
            return Ok(());
        }
        let uploads = self.db.scan::<Upload>(&m::uploads())?;
        let live = self.live();
        for msg in all.iter_mut().filter(|m| goes(m)) {
            let Body::Media { size, .. } = msg.body else { continue };
            let each = usize::from(attachments::count(size));
            let ours = uploads.iter().filter(|(_, u)| u.message == msg.seq);
            let given = ours.filter_map(|(_, u)| live.given.get(&u.id)).copied().map(usize::from);
            // One file is one part, so whoever has confirmed it has all of it.
            let people = u16::from(msg.people).saturating_sub(msg.missed.into());
            let have = usize::from(people.saturating_sub(msg.unacked));
            let done = have * each + given.sum::<usize>();
            let whole = usize::from(people) * each;
            msg.progress = Some((done.min(whole), whole));
        }
        Ok(())
    }

    /// Whoever we know ourselves is shown in a group under our name for them: they cannot call themselves a stranger.
    pub(crate) fn name_authors<'a>(
        &self,
        all: impl IntoIterator<Item = &'a mut Message>,
    ) -> Result<()> {
        let mut known: Option<Vec<Contact>> = None;
        for msg in all {
            let quoted = msg.quote.as_mut().and_then(|q| q.from.as_mut());
            let authors = msg.from.as_mut().into_iter().chain(quoted);
            let mut nobody = None;
            let authors = authors.map(|(peer, name)| (&*peer, name, None));
            let ticks = msg.ticks.iter_mut().filter(|t| !t.mine);
            let ticks = ticks.map(|t| (&t.peer, &mut t.name, Some(&mut t.contact)));
            for (peer, name, contact) in authors.chain(ticks) {
                let known = match &mut known {
                    Some(known) => known,
                    None => {
                        let shelf = self.shelf()?;
                        let all = self.db.scan::<Contact>(&m::contacts())?.into_iter();
                        let shown = |c: &Contact| !c.hidden && !shelf.veiled(c.id);
                        known.insert(all.map(|(_, c)| c).filter(shown).collect())
                    }
                };
                let theirs = || known.iter().filter(|c| c.peer == Some(*peer));
                if let Some(c) = theirs().find(|c| !c.name.is_empty()).or_else(|| theirs().next()) {
                    // The name from a group says more than that we have none.
                    if !c.name.is_empty() || name.is_empty() {
                        *name = self.title(c);
                    }
                    *contact.unwrap_or(&mut nobody) = Some(c.id);
                }
            }
        }
        Ok(())
    }

    fn quote(&self, chat: u32, to: &MessageId, now: u64) -> Result<Option<Quote>> {
        let Some(seq) = self.db.get::<u64>(&m::named(chat, &self.db.name(to)?))? else {
            return Ok(None);
        };
        let fading: Option<Fading> = self.db.get(&m::fading(chat, seq))?;
        let Some(msg) = self.db.get::<Message>(&m::message(chat, seq))? else { return Ok(None) };
        let gone = fading.is_some_and(|f| f.over(&msg, now));
        let unseen = fading.is_some_and(|f| f.unseen(&msg));
        let Message { outgoing, from, body, .. } = msg;
        let body = if unseen { Body::Text("…".into()) } else { body };
        Ok((!gone).then_some(Quote { seq, outgoing, from, body }))
    }

    pub fn send_text(&self, chat: u32, text: impl Into<Styled>) -> Result<()> {
        self.answer_text(chat, None, text)
    }

    /// The same in reply to letter `to`.
    pub fn answer_text(&self, chat: u32, to: Option<u64>, text: impl Into<Styled>) -> Result<()> {
        let typed = text.into().trim();
        let text = typed.hide_marked();
        self.post(chat, to, |t, _| {
            // Together with the letter: closed between the two, the program would offer to send it again.
            let draft = t.get::<Draft>(&m::draft(chat))?.unwrap_or_default();
            if !typed.is_empty() && draft.text.trim() == typed {
                self.put_draft(t, chat, Draft { text: Styled::default(), ..draft })?;
            }
            Ok(Body::Text(text))
        })
    }

    /// Sends a list, in answer to the letter `to` if there is one. The one that was being written goes from the draft.
    pub fn send_list(&self, chat: u32, to: Option<u64>, list: &Checklist) -> Result<()> {
        self.post_list(chat, to, list, true)
    }

    /// Sends a list that is not the one being written: that one stays in the draft.
    pub fn send_other_list(&self, chat: u32, list: &Checklist) -> Result<()> {
        self.post_list(chat, None, list, false)
    }

    fn post_list(&self, chat: u32, to: Option<u64>, list: &Checklist, drafted: bool) -> Result<()> {
        let list = list.clean();
        if list.points.is_empty() {
            return Err(ClientError::BadInput);
        }
        if list.points.len() > MAX_POINTS {
            return Err(ClientError::TooLarge);
        }
        self.post(chat, to, |t, _| {
            let draft = t.get::<Draft>(&m::draft(chat))?.unwrap_or_default();
            if drafted && draft.list.is_some() {
                self.put_draft(t, chat, Draft { list: None, ..draft })?;
            }
            Ok(Body::List(list))
        })
    }

    /// Sends a place, in answer to the letter `to` if there is one.
    pub fn send_spot(&self, chat: u32, to: Option<u64>, spot: Spot, once: bool) -> Result<()> {
        if !spot.valid() {
            return Err(ClientError::BadInput);
        }
        if once {
            return self.answer_media(chat, to, spot.encode(), Kind::Spot, true);
        }
        self.post(chat, to, |_, _| Ok(Body::Spot(spot)))
    }

    /// A new message to a contact or a group. `body` receives its number.
    pub(crate) fn post(
        &self,
        chat: u32,
        to: Option<u64>,
        body: impl FnOnce(&mut Tx<'_>, u64) -> Result<Body>,
    ) -> Result<()> {
        self.post_as(chat, to, None, body)
    }

    /// The same for a letter about a story of this contact.
    pub(crate) fn post_as(
        &self,
        chat: u32,
        to: Option<u64>,
        story: Option<About>,
        body: impl FnOnce(&mut Tx<'_>, u64) -> Result<Body>,
    ) -> Result<()> {
        let calls = self.db.write(|t| {
            // Only the group needs them now: the private chat was deleted while a file was being prepared.
            if Contact::load(t, chat)?.is_some_and(|c| c.hidden) {
                return Err(ClientError::NotFound);
            }
            blocked::stop(t, chat)?;
            let seq = t.next(m::COUNTER)?;
            let body = body(t, seq)?;
            if let Some(c) = t.get::<Channel>(&m::channel(chat))? {
                if to.is_some() {
                    return Err(ClientError::NotFound);
                }
                channels::publish(self, t, c, seq, body)?;
                return Ok(Vec::new());
            }
            groups::send(self, t, chat, seq, (to, story), body)
        })?;
        self.emit(Event::Messages(chat));
        self.aging.notify_one();
        self.hurry(calls);
        Ok(())
    }

    /// A new letter of the chat: it has its own number and time.
    pub(crate) fn mark(&self, chat: u32) -> Result<Mark> {
        self.marks(chat, 1)?.pop().ok_or(ClientError::Internal)
    }

    /// Several at once, one right after the other whatever becomes of the clock.
    pub(crate) fn marks(&self, chat: u32, many: usize) -> Result<Vec<Mark>> {
        let first_ms = {
            // The peer orders letters by time: two within one millisecond it would mix up.
            // If the clock was set back, we trust the clock.
            let (mut live, now) = (self.live(), now_ms());
            let near = live.written_ms.saturating_sub(now) < 1000;
            let first = if near { now.max(live.written_ms + 1) } else { now };
            live.written_ms = first + (many as u64).saturating_sub(1);
            first
        };
        (first_ms..)
            .take(many)
            .map(|time_ms| {
                let mut id = random::<16>()?;
                if let Some(last) = id.last_mut() {
                    *last = 0;
                }
                Ok(Mark { chat, message: None, upload: None, id, time_ms })
            })
            .collect()
    }

    pub(crate) fn enqueue(&self, t: &mut Tx<'_>, contact: u32, bodies: Vec<Wire>) -> Result<()> {
        self.enqueue_as(t, contact, bodies, &self.mark(contact)?)
    }

    /// Puts the content into the queue. Parts of one message get a common id with the number at the end.
    pub(crate) fn enqueue_as(
        &self,
        t: &mut Tx<'_>,
        contact: u32,
        bodies: Vec<Wire>,
        mark: &Mark,
    ) -> Result<()> {
        if Contact::load(t, contact)?.is_none() {
            return Err(ClientError::NotFound);
        }
        let Mark { mut id, time_ms, .. } = *mark;
        for (part, body) in (0u8..).zip(bodies) {
            if let Some(last) = id.last_mut() {
                *last = part;
            }
            let raw = Content { id, time_ms, body }.encode()?;
            // The time of a pin may be ahead, that of the queue is ours.
            let since = time_ms.min(now_ms());
            let mut item = Outgoing::new(contact, Payload::Content { id, raw }, since);
            (item.chat, item.message, item.upload) = (mark.chat, mark.message, mark.upload);
            self.add_item(t, &item)?;
        }
        Ok(())
    }

    pub(crate) fn enqueue_handshake(
        &self,
        t: &mut Tx<'_>,
        contact: u32,
        to: &Queue,
        plains: Vec<Vec<u8>>,
    ) -> Result<()> {
        for plain in plains {
            let mut item = Outgoing::new(contact, Payload::Handshake { plain }, now_ms());
            item.to = Some(to.clone());
            self.add_item(t, &item)?;
        }
        Ok(())
    }

    /// If the transaction is later rolled back, the extra entry in memory is harmless: it will not be found in the database.
    pub(crate) fn add_item(&self, t: &mut Tx<'_>, item: &Outgoing) -> Result<u64> {
        let seq = t.next(m::COUNTER)?;
        t.put(&m::out_item(seq), item)?;
        let mut live = self.live();
        live.newest = seq;
        live.outbox.insert(seq, outbox::Meta::of(item));
        Ok(seq)
    }

    // --- background work ---

    /// Runs until the task is cancelled: together with it the network keys leave memory too.
    pub async fn run(self: &Arc<Self>) {
        {
            // The previous `run` could have been cancelled in the middle of an exchange.
            let mut live = self.live();
            live.outbox.values_mut().for_each(outbox::Meta::release);
            (live.peers, live.cut, live.mailbox) = (HashMap::new(), false, None);
        }
        tokio::join!(
            self.net.run(),
            service::run(self),
            network::run(self),
            attachments::run(self),
            channels::run(self),
            echoes::run(self),
            groups::run(self),
            lan::run(self),
            fading::run(self),
            stories::run(self),
            tongues::run(self),
            offline::serve(self),
            self.chores()
        );
    }

    async fn chores(&self) {
        loop {
            // If it fails, we try in an hour: everything here can wait.
            let _ = self
                .tidy()
                .and_then(|()| self.recheck_carried())
                .and_then(|_| places::renew(self, today()))
                .and_then(|()| groups::tend(self));
            tokio::time::sleep(CHORES).await;
        }
    }
}

/// Letters that came in a row stand by the clock of their sender. A line about members or the timer carries
/// our clock: it stays where it came. Posts of a channel are numbered, they do not come here.
fn in_order(all: &mut [Message]) {
    let theirs = |m: &Message| !m.outgoing && m.body.is_letter();
    for run in all.chunk_by_mut(|a, b| theirs(a) && theirs(b)) {
        run.sort_by_key(|m| m.time_ms);
    }
}

/// What stands below letter `seen` or came after letter `known`. The first is not the same as what came after
/// `seen`: see `in_order`.
pub(crate) fn below(
    t: &Tx<'_>,
    chat: u32,
    (seen, shown): (u64, &HashSet<u64>),
    known: u64,
) -> Result<Vec<Message>> {
    let all = m::messages(chat);
    let theirs = |m: &Message| !m.outgoing && m.body.is_letter();
    // As in `Client::messages`: one whose time is over is not on the screen, and does not stand between the others.
    let (fading, now) = (t.scan::<Fading>(&m::fading_in(chat))?, now_ms());
    let fading: HashMap<_, _> = fading.iter().map(|(key, f)| (m::seq_of(key), f)).collect();
    let over = |msg: &Message| fading.get(&msg.seq).is_some_and(|f| f.over(msg, now));
    let mut most = OVERTAKEN + 1;
    let mut near = loop {
        let near = t.last::<Message>(&all, &m::message(chat, seen), most)?;
        // The whole run in which `seen` stands: its letters may have come in any order.
        // shortcut: up to a thousand, more than a window shows; a longer run is cut there.
        let whole = near.first().is_none_or(|(_, m)| !theirs(m) && !over(m));
        if near.len() < most || most > 1000 || whole {
            break near;
        }
        most *= 4;
    };
    near.extend(t.scan_from::<Message>(&all, &m::message(chat, seen.saturating_add(1)))?);
    let mut near: Vec<_> = near.into_iter().map(|(_, msg)| msg).collect();
    near.retain(|msg| !over(msg));
    // One of those on the screen has gone since, and those it stood between may have changed places.
    let mut torn = false;
    for seq in shown.iter().filter(|seq| near.iter().all(|msg| msg.seq != **seq)) {
        torn |= t.get::<Message>(&m::message(chat, *seq))?.is_none_or(|msg| over(&msg));
    }
    if !t.has(&m::channel(chat))? {
        in_order(&mut near);
    }
    let at = near.iter().position(|msg| msg.seq == seen);
    let mut place = 0;
    near.retain(|msg| {
        place += 1;
        // If it is gone already, nobody knows what stood below it, except for those that are on the screen too: it will
        // name another one at once.
        let there = shown.contains(&msg.seq);
        let lost = seen != u64::MAX && !there;
        msg.seq > known || at.map_or(lost, |at| place > at + 1 && !(torn && there))
    });
    Ok(near)
}

fn read_mailbox(text: &str) -> Result<Mailbox> {
    let raw = decode_link(MAILBOX, text)?;
    let (at, pass) = raw.split_first_chunk().ok_or(ClientError::BadInput)?;
    let pass: Zeroizing<[u8; 48]> =
        Zeroizing::new(pass.try_into().map_err(|_| ClientError::BadInput)?);
    Ok(Mailbox { at: *at, pass })
}

/// The number under which a contact writes to our mailbox. Zero is our own.
fn new_writer() -> Result<u64> {
    Ok(u64::from_be_bytes(random()?).max(1))
}

/// A name as it is kept.
pub fn clean_name(name: &str) -> Result<String> {
    let name: String = name.chars().filter(|c| !unseen(*c)).collect();
    let mut name: String = name.trim().chars().take(MAX_NAME).collect();
    // A longer one will not go over the network: let ours be the same.
    name.truncate(name.floor_char_boundary(NAME));
    if blank(&name) { Err(ClientError::BadInput) } else { Ok(name) }
}

/// What a contact is called after a list of a group. Nothing may be left of it, once our signs are gone and it is cut to its length.
pub(crate) fn member_name(name: &str) -> String {
    clean_name(&unsigned(name)).unwrap_or_default()
}

/// The keys of everything that the chat with this number can be.
pub(crate) fn chats(chat: u32) -> [Vec<u8>; 3] {
    [m::contact(chat), m::group(chat), m::channel(chat)]
}

/// The mark that a link has been used, with the number of its contact.
fn used(t: &Tx<'_>, invite: &Invite) -> Result<Vec<u8>> {
    Ok(m::joined(&t.name(&h384(&[b"msgr/v1/joined", &invite.secret[..]])[..])?))
}

fn new_contact(t: &mut Tx<'_>, name: &str, stage: Stage, inbox: Queue) -> Result<Contact> {
    let id = u32::try_from(t.next(m::CONTACT_COUNTER)?).map_err(|_| ClientError::TooLarge)?;
    Ok(Contact {
        id,
        name: if blank(name) { String::new() } else { clean_name(name)? },
        created_day: today(),
        peer: None,
        verified: false,
        stage,
        send: None,
        recv: vec![Inbox::new(inbox, today())],
        ratchet: None,
        made: t.next(m::COUNTER)?,
        assembly: Assembly::default(),
        acks: Vec::new(),
        unread: 0,
        queue_number: 0,
        peer_queue_number: 0,
        place: Place::default(),
        told: 0,
        knows: None,
        by_door: false,
        door: None,
        writer: new_writer()?,
        near_day: 0,
        hidden: false,
        via: None,
        renew: None,
        restored: false,
        link: None,
        again: Vec::new(),
        called: None,
        card: Card::default(),
        carded: 0,
        written: false,
        dropped: false,
    })
}

#[cfg(test)]
mod tests;
