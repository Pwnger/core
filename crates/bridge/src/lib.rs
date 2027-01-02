//! The bridge to Kotlin and Swift: the core's calls in a form UniFFI understands. There is no logic of its own here.
//! The calls wait for an answer, so they are not made from the UI thread.

#[cfg(target_os = "ios")]
mod disguise;
mod text;
mod views;

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use msgr_core::client::{Client, ClientError, Event, Options};
use msgr_core::db::DbError;
use msgr_core::files::{MAX_FILE, SMALL};
use msgr_core::identity::Seed;
use msgr_core::media::{
    Speech, decode_voice, open_photo, prepare_photo, preview_photo, trim_voice,
};
use msgr_core::model::{Attached, Draft, Spot};
use msgr_core::nearby::Near;
use msgr_core::sets::Pack;
use msgr_core::stories::OURS;
use msgr_core::{content, echoes, fading, reactions, shelf, stories};
use msgr_net::crypto::Bytes;
use msgr_net::tor::{
    Country, EYES, Rules, missing, parse_bridges, parse_countries, show_countries,
};
use msgr_pack::Frame;
use msgr_words::{SHARED, choose, closest, tr};
use tokio::runtime::Runtime;
use tokio::sync::broadcast::error::RecvError;
use zeroize::Zeroizing;

use text::Words;
use views::{
    Audience, Blocked, Card, Channel, Contact, Content, Finding, Group, Letter, Listed, Network,
    Own, Picture, Roster, Shape, Status, Story, TongueHeard, TongueOffer, Tongues, Unsent, count,
};

uniffi::setup_scaffolding!("msgr");

/// Compressed sound of one second.
const SECOND: usize = 50 * 41;
/// The radio is slow: 8 MiB take several minutes.
const MEETING: Duration = Duration::from_secs(600);

/// An error in words, in the language of the interface.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum Trouble {
    #[error("{0}")]
    Said(&'static str),
    /// The duress password was given: the database is gone, it is time to close.
    #[error("{0}")]
    Erased(&'static str),
}

impl From<ClientError> for Trouble {
    fn from(e: ClientError) -> Self {
        let words = tr(e.text());
        if e == ClientError::Db(DbError::Erased) { Self::Erased(words) } else { Self::Said(words) }
    }
}

impl From<msgr_core::Error> for Trouble {
    fn from(e: msgr_core::Error) -> Self {
        ClientError::from(e).into()
    }
}

type Result<T> = std::result::Result<T, Trouble>;

/// The language of errors and of the log: the one the system has chosen for the interface.
#[uniffi::export]
pub fn speak(language: &str) {
    choose(&[], closest(SHARED, language));
}

/// Where complaints, reports of abuse and questions of security are taken.
#[uniffi::export]
pub fn complaints() -> String {
    msgr_words::first::COMPLAINTS.into()
}

/// Reactions offered as a choice.
#[uniffi::export]
pub fn usual_reactions() -> Vec<String> {
    reactions::USUAL.map(Into::into).into()
}

/// A number of views or reactions as it stands under a post: 999, 1k, 10.4k.
#[uniffi::export]
pub fn brief(count: i32) -> String {
    echoes::brief(count.try_into().unwrap_or(0))
}

/// All emoji of a kind, in the language of the screen.
#[derive(uniffi::Record)]
pub struct Smiles {
    pub name: String,
    /// The one that stands for the whole kind.
    pub sign: String,
    pub all: Vec<Smile>,
}

#[derive(uniffi::Record)]
pub struct Smile {
    pub text: String,
    pub name: String,
    /// The same with other colours of the skin, as a man and as a woman.
    pub others: Vec<String>,
}

#[uniffi::export]
pub fn all_smiles(language: &str) -> Vec<Smiles> {
    let smile = |e: &msgr_emoji::Emoji| Smile {
        text: e.text.into(),
        name: e.name(language).into(),
        others: e.others.iter().copied().map(Into::into).collect(),
    };
    let kind = |group: &msgr_emoji::Group| Smiles {
        name: group.name(language).into(),
        sign: group.sign.into(),
        all: group.all.iter().map(smile).collect(),
    };
    msgr_emoji::groups().iter().map(kind).collect()
}

/// Emoji with these words, in any of our languages.
#[uniffi::export]
pub fn find_smiles(words: &str) -> Vec<String> {
    msgr_emoji::search(words).into_iter().map(|e| e.text.into()).collect()
}

/// Which set a sticker belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, uniffi::Enum)]
pub enum Source {
    /// One of the program itself.
    Ours { set: i32 },
    /// One that the person has added.
    Kept { id: i64 },
    /// Single ones, taken from letters. A sticker has a number of its own here, not its place in a set.
    Mine,
}

impl From<msgr_stickers::Source> for Source {
    fn from(s: msgr_stickers::Source) -> Self {
        match s {
            msgr_stickers::Source::Ours(set) => Self::Ours { set: set.into() },
            msgr_stickers::Source::Kept(id) => Self::Kept { id: id.cast_signed() },
            msgr_stickers::Source::Mine => Self::Mine,
        }
    }
}

impl TryFrom<Source> for msgr_stickers::Source {
    type Error = ClientError;

    fn try_from(s: Source) -> std::result::Result<Self, ClientError> {
        match s {
            Source::Ours { set } => {
                set.try_into().map(Self::Ours).map_err(|_| ClientError::NotFound)
            }
            Source::Kept { id } => Ok(Self::Kept(id.cast_unsigned())),
            Source::Mine => Ok(Self::Mine),
        }
    }
}

#[derive(uniffi::Record)]
pub struct StickerSet {
    pub source: Source,
    /// In English: a name to be shown, not to be translated.
    pub name: String,
    /// The name with a part of the hash of its file, if it is not one of the program itself.
    pub full: Option<String>,
    pub stickers: Vec<StickerFit>,
}

#[derive(uniffi::Record)]
pub struct StickerAbout {
    pub name: String,
    /// What it goes with. The first one stands for it in a letter.
    pub emoji: Vec<String>,
}

impl From<msgr_pack::Sticker> for StickerAbout {
    fn from(s: msgr_pack::Sticker) -> Self {
        Self { name: s.word, emoji: s.emoji }
    }
}

#[derive(uniffi::Record)]
pub struct StickerPlace {
    pub source: Source,
    pub number: i64,
}

/// A sticker of the panel.
#[derive(uniffi::Record)]
pub struct StickerFit {
    pub place: StickerPlace,
    pub about: StickerAbout,
}

fn fit(source: msgr_stickers::Source, number: u64, about: msgr_pack::Sticker) -> StickerFit {
    let place = StickerPlace { source: source.into(), number: number.cast_signed() };
    StickerFit { place, about: about.into() }
}

/// A set of stickers from a letter or from a file: everything in it but the pixels has been checked.
#[derive(uniffi::Object)]
pub struct StickerPack(Pack);

/// A set as a file of the device.
#[derive(uniffi::Record)]
pub struct PackFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// `name` is what the file is called: the part of the hash in it has to be right.
#[uniffi::export]
pub fn open_pack(name: Option<String>, file: Vec<u8>) -> Result<Arc<StickerPack>> {
    Ok(Arc::new(StickerPack(Pack::open(file, name.as_deref())?)))
}

/// The heaviest file of a set.
#[uniffi::export]
pub fn heaviest_pack() -> i32 {
    count(msgr_pack::MOST)
}

#[uniffi::export]
impl StickerPack {
    pub fn name(&self) -> String {
        self.0.set.name.clone()
    }

    pub fn full(&self) -> String {
        self.0.full.clone()
    }

    pub fn stickers(&self) -> Vec<StickerAbout> {
        self.0.set.stickers.iter().cloned().map(Into::into).collect()
    }

    /// Decodes all of them, and only then the set may be passed on. May take many seconds.
    pub fn check(&self) -> Result<()> {
        Ok(self.0.check()?)
    }

    /// One of them, decoded to the last frame. `None`: its pixels are damaged.
    pub fn open(&self, number: i32) -> Option<Arc<Moving>> {
        let player = self.0.sticker(number.try_into().ok()?)?;
        Some(Moving::new(msgr_stickers::Moving::Theirs(player)))
    }

    pub fn file(&self) -> PackFile {
        let (name, bytes) = self.0.file();
        PackFile { name, bytes: bytes.to_vec() }
    }
}

/// Whether a former database is still being overwritten: until then its real password opens what is left of it, and the
/// program must not be stopped.
#[uniffi::export]
pub fn is_erasing() -> bool {
    msgr_core::db::is_erasing()
}

/// Our page where people make sets of their own.
#[uniffi::export]
pub fn sticker_maker() -> String {
    msgr_stickers::MAKER.into()
}

/// What a sticker of ours is called. `None`: a newer version of the program has more of them.
#[uniffi::export]
pub fn sticker_name(set: i32, number: i32) -> Option<String> {
    let about = msgr_stickers::about(set.try_into().ok()?, number.try_into().ok()?)?;
    Some(about.name.into())
}

/// A sticker of ours. `None`: a newer version of the program has more of them.
#[uniffi::export]
pub fn our_sticker(set: i32, number: i32) -> Option<Arc<Moving>> {
    let (set, number) = (set.try_into().ok()?, number.try_into().ok()?);
    Some(Moving::new(msgr_stickers::Moving::ours(set, number)?))
}

/// A sticker on the screen. Every call draws a picture: not for the thread of the screen.
#[derive(uniffi::Object)]
pub struct Moving(Mutex<msgr_stickers::Moving>);

/// A frame: the colours are multiplied by the alpha already.
#[derive(uniffi::Record)]
pub struct Shot {
    pub picture: Picture,
    /// How long it stays.
    pub ms: i64,
}

impl Moving {
    fn new(moving: msgr_stickers::Moving) -> Arc<Self> {
        Arc::new(Self(Mutex::new(moving)))
    }
}

impl From<Frame> for Shot {
    fn from(f: Frame) -> Self {
        let picture = Picture { width: count(f.width), height: count(f.height), rgba: f.rgba };
        Self { picture, ms: f.ms.into() }
    }
}

#[uniffi::export]
impl Moving {
    /// How it stands, no wider and no higher than `side`.
    pub fn still(&self, side: i32) -> Option<Shot> {
        Some(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .still(side.unsigned_abs().max(1))?
                .into(),
        )
    }

    /// The next frame. `None` after the last one, and then it begins anew.
    pub fn next(&self, side: i32) -> Option<Shot> {
        Some(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .next(side.unsigned_abs().max(1))?
                .into(),
        )
    }
}

/// Lifetimes of disappearing messages in seconds offered as a choice; 0 means off.
#[uniffi::export]
pub fn usual_spans() -> Vec<i32> {
    fading::USUAL.map(|s| s.try_into().unwrap_or(i32::MAX)).into()
}

/// The biggest file that can be sent at all.
#[uniffi::export]
pub fn largest() -> i64 {
    MAX_FILE.try_into().unwrap_or(i64::MAX)
}

/// The password of a hidden chat cannot be shorter.
#[uniffi::export]
pub fn shortest_hidden() -> i32 {
    shelf::MIN_HIDDEN.try_into().unwrap_or(i32::MAX)
}

/// Whatever is sent to this number becomes a story of ours, and a recording waits there like in a chat.
#[uniffi::export]
pub fn ours() -> i64 {
    OURS.into()
}

/// How many characters a line about oneself holds.
#[uniffi::export]
pub fn longest_about() -> i32 {
    content::ABOUT.try_into().unwrap_or(i32::MAX)
}

/// How many points a list holds.
#[uniffi::export]
pub fn most_points() -> i32 {
    content::MAX_POINTS.try_into().unwrap_or(i32::MAX)
}

/// How many characters a point of a list and its title hold.
#[uniffi::export]
pub fn longest_point() -> i32 {
    content::POINT.try_into().unwrap_or(i32::MAX)
}

/// How many characters the name holds that a person gives themselves.
#[uniffi::export]
pub fn longest_name() -> i32 {
    content::OWN_NAME.try_into().unwrap_or(i32::MAX)
}

/// How many stories of one person live at a time.
#[uniffi::export]
pub fn most_stories() -> i32 {
    stories::MAX_ALIVE.try_into().unwrap_or(i32::MAX)
}

/// How many bytes a story holds.
#[uniffi::export]
pub fn story_room() -> i64 {
    stories::MAX_STORY.try_into().unwrap_or(i64::MAX)
}

/// Bridge lines from a pasted text or QR code. Empty means there are no bridges in it.
#[uniffi::export]
pub fn bridges(text: &str) -> Vec<String> {
    parse_bridges(text).unwrap_or_default()
}

/// The countries of the "5, 9 or 14 Eyes".
#[uniffi::export]
pub fn eyes(count: i32) -> Vec<String> {
    codes(EYES.get(..usize::try_from(count).unwrap_or(0)).unwrap_or_default())
}

fn codes(countries: &[Country]) -> Vec<String> {
    countries.iter().map(|c| show_countries(&[*c])).collect()
}

#[uniffi::export]
pub fn is_channel(link: &str) -> bool {
    Client::is_channel(link)
}

#[derive(uniffi::Enum)]
pub enum Change {
    Everything,
    Contacts,
    Messages { chat: i64 },
    Stories,
    Languages,
    Status,
}

#[uniffi::export(with_foreign)]
pub trait Listener: Send + Sync {
    fn changed(&self, what: Change);
}

#[uniffi::export(with_foreign)]
pub trait Watched: Send + Sync {
    /// Whether the page is still there. Not `open`: with a word of Swift the header made for it does not compile.
    fn is_shown(&self) -> bool;
}

#[derive(uniffi::Record)]
pub struct Invitation {
    pub contact: i64,
    pub link: String,
}

#[derive(uniffi::Record)]
pub struct Exchanged {
    pub own: i64,
    pub carried: i64,
    pub given: i64,
}

/// A line of the connection journal.
#[derive(uniffi::Record)]
pub struct Step {
    pub time_ms: i64,
    pub text: String,
}

/// The open database and network. Disappears on locking together with the keys.
#[derive(uniffi::Object)]
pub struct Session {
    client: Arc<Client>,
    runtime: Mutex<Option<Runtime>>,
}

fn id(chat: i64) -> std::result::Result<u32, ClientError> {
    u32::try_from(chat).map_err(|_| ClientError::NotFound)
}

fn ids(all: Vec<i64>) -> std::result::Result<Vec<u32>, ClientError> {
    all.into_iter().map(id).collect()
}

fn named(story: &[u8]) -> std::result::Result<content::MessageId, ClientError> {
    story.try_into().map_err(|_| ClientError::BadInput)
}

/// A voice message being recorded. It is written down every second, so a crash costs no more.
#[derive(uniffi::Object)]
pub struct Dictation {
    client: Arc<Client>,
    blob: u64,
    /// The encoder, how much is in the file and what is not there yet.
    state: Mutex<(Speech, u32, Vec<u8>)>,
}

#[uniffi::export]
impl Dictation {
    /// Sound: 16 kHz, mono, 16 bits, the low byte first. `false` once the longest message is over.
    pub fn add(&self, sound: &[u8]) -> Result<bool> {
        let samples: Vec<i16> =
            sound.as_chunks().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match state.0.add(&samples) {
            Ok(more) => state.2.extend(more),
            Err(ClientError::TooLarge) => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        if state.2.len() >= SECOND {
            self.store(&mut state)?;
        }
        Ok(true)
    }

    /// Everything that was said is in the file.
    pub fn finish(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match state.0.finish() {
            Ok(last) => state.2.extend(last),
            // The longest message is over, and this is its end.
            Err(ClientError::TooLarge) => {}
            Err(e) => return Err(e.into()),
        }
        self.store(&mut state)
    }
}

impl Dictation {
    fn store(&self, (_, at, ready): &mut (Speech, u32, Vec<u8>)) -> Result<()> {
        self.client.write_file(self.blob, *at, ready)?;
        *at += u32::try_from(ready.len()).unwrap_or(0);
        ready.clear();
        Ok(())
    }
}

/// The previous session closes the database when all its exchanges have ended: we wait up to 10 seconds.
fn once_closed<T>(
    open: impl Fn() -> std::result::Result<T, ClientError>,
) -> std::result::Result<T, ClientError> {
    let since = Instant::now();
    loop {
        match open() {
            Err(ClientError::Db(DbError::Busy)) if since.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

/// Erases the database, its keys and all the databases set aside here.
#[uniffi::export]
pub fn destroy(path: &str) -> Result<()> {
    Ok(once_closed(|| Client::destroy(Path::new(path)))?)
}

/// Chosen when the person decides to publish: a video takes minutes to prepare.
#[derive(uniffi::Object)]
pub struct Readers(stories::Readers);

/// A file that is ready to be published.
#[derive(uniffi::Record)]
pub struct Part {
    pub blob: i64,
    pub shape: Shape,
}

#[uniffi::export]
impl Session {
    #[uniffi::constructor]
    pub fn unlock(path: String, password: String) -> Result<Arc<Self>> {
        let password = Zeroizing::new(password);
        let open = || Client::open(Path::new(&path), &password, options());
        Ok(Self::start(once_closed(open)?, threads()?))
    }

    /// A new identity or, if words are given, an old one. An old database at this path is set aside.
    #[uniffi::constructor]
    pub fn create(path: String, password: String, words: Option<String>) -> Result<Arc<Self>> {
        let password = Zeroizing::new(password);
        let seed = match words.map(Zeroizing::new) {
            Some(words) => Seed::from_words(&words)?,
            None => Seed::generate()?,
        };
        Self::replace(&path, &password, &seed, None)
    }

    /// All messages from the copy `from`: only the words of the same identity can open it.
    #[uniffi::constructor]
    pub fn restore(
        path: String,
        password: String,
        words: String,
        from: String,
    ) -> Result<Arc<Self>> {
        let password = Zeroizing::new(password);
        let seed = Seed::from_words(&Zeroizing::new(words))?;
        Self::replace(&path, &password, &seed, Some(Path::new(&from)))
    }

    /// Wipes the keys and closes the database. After this the object is good for nothing.
    pub fn lock(&self) {
        let runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(runtime) = runtime {
            runtime.shutdown_timeout(Duration::from_secs(2));
        }
    }

    pub fn listen(&self, listener: Arc<dyn Listener>) {
        let mut events = self.client.events();
        let listen = async move {
            loop {
                listener.changed(match events.recv().await {
                    Ok(Event::Contacts) => Change::Contacts,
                    Ok(Event::Messages(chat)) => Change::Messages { chat: chat.into() },
                    Ok(Event::Status) => Change::Status,
                    Ok(Event::Stories) => Change::Stories,
                    Ok(Event::Languages) => Change::Languages,
                    // We fell behind: everything has to be reread.
                    Err(RecvError::Lagged(_)) => Change::Everything,
                    Err(RecvError::Closed) => return,
                });
            }
        };
        if let Some(runtime) = &*self.runtime.lock().unwrap_or_else(PoisonError::into_inner) {
            runtime.spawn(listen);
        }
    }

    pub fn status(&self) -> Status {
        self.client.status().into()
    }

    /// What happened with the connection since start, oldest to newest.
    pub fn journal(&self) -> Vec<Step> {
        let step = |(ms, step): (u64, msgr_net::net::Step)| Step {
            time_ms: i64::try_from(ms).unwrap_or(i64::MAX),
            text: tr(step.text()).to_owned(),
        };
        self.client.journal().into_iter().map(step).collect()
    }

    /// Whether anything still waits to be sent, in the hidden chats too, or a former database is still being overwritten.
    /// Not to be shown: it would give them away.
    pub fn is_busy(&self) -> bool {
        self.client.is_busy() || msgr_core::db::is_erasing()
    }

    pub fn reconnect(&self) {
        self.client.reconnect();
    }

    /// The person has opened the app: the next try to enter Tor does not wait.
    pub fn hasten(&self) {
        self.client.hasten();
    }

    pub fn contacts(&self) -> Result<Vec<Contact>> {
        Ok(self.client.contacts()?.into_iter().map(Into::into).collect())
    }

    pub fn groups(&self) -> Result<Vec<Group>> {
        Ok(self.client.groups()?.into_iter().map(Into::into).collect())
    }

    pub fn channels(&self) -> Result<Vec<Channel>> {
        Ok(self.client.channels()?.into_iter().map(Into::into).collect())
    }

    /// The last `limit` messages, oldest first.
    pub fn messages(&self, chat: i64, limit: i32) -> Result<Vec<Letter>> {
        let limit = usize::try_from(limit).unwrap_or(0);
        Ok(self.client.messages(id(chat)?, limit)?.into_iter().map(Into::into).collect())
    }

    /// The last letter of the other side to come, wherever in the chat it stands.
    pub fn newest(&self, chat: i64) -> Result<Option<Letter>> {
        // A notification has the words as they came: the translation is made only when the chat is open.
        let newest = self.client.newest(id(chat)?)?;
        Ok(newest.map(|letter| msgr_core::model::Message { translation: None, ..letter }.into()))
    }

    /// Whether a letter is still here: it may disappear while it is being answered.
    pub fn is_here(&self, chat: i64, seq: i64) -> Result<bool> {
        Ok(self.client.is_here(id(chat)?, seq.cast_unsigned())?)
    }

    /// The conversation on screen: we try to call its people ahead of time.
    pub fn look(&self, chat: Option<i64>) {
        self.client.set_active(chat.and_then(|c| id(c).ok()));
    }

    /// `seen` is the lowest letter on the screen, `shown` are all that are there, and `newest` is the last to come of
    /// those that have been there: what came after it is still unread, and only `shown` begin to fade. Zeros and
    /// nothing for a chat without letters.
    pub fn mark_read(&self, chat: i64, seen: i64, newest: i64, shown: Vec<i64>) -> Result<()> {
        let shown = shown.into_iter().map(i64::cast_unsigned).collect();
        let (seen, newest) = (seen.cast_unsigned(), newest.cast_unsigned());
        Ok(self.client.mark_read(id(chat)?, seen, newest, &shown)?)
    }

    /// The letters on the screen have changed, and nothing among them is new to read: what is being translated depends on it.
    pub fn on_screen(&self, chat: i64, shown: Vec<i64>) -> Result<()> {
        self.client.on_screen(id(chat)?, shown.into_iter().map(i64::cast_unsigned));
        Ok(())
    }

    /// How many seconds after reading new messages disappear, 0 means they stay.
    pub fn timer(&self, chat: i64) -> Result<i32> {
        Ok(self.client.timer(id(chat)?)?.try_into().unwrap_or(i32::MAX))
    }

    pub fn set_timer(&self, chat: i64, seconds: i32) -> Result<()> {
        let seconds = u32::try_from(seconds).map_err(|_| ClientError::BadInput)?;
        Ok(self.client.set_timer(id(chat)?, seconds)?)
    }

    /// Languages of the person as the system names them, the best known first: letters are translated into the first of them
    /// unless another one was chosen.
    pub fn speaks(&self, tags: Vec<String>) {
        self.client.speaks(tags);
    }

    /// The languages that can be had for translation.
    pub fn tongue_offers(&self) -> Vec<TongueOffer> {
        self.client.languages().into_iter().map(Into::into).collect()
    }

    /// Codes of languages the person most likely understands, for whom there is no translation into their own.
    pub fn near_tongues(&self) -> Vec<String> {
        self.client.near_tongues()
    }

    pub fn tongues(&self) -> Result<Tongues> {
        let (own, all) = self.client.tongues()?;
        let trouble = self.client.tongue_trouble().map(|e| tr(e.text()).to_owned());
        Ok(Tongues { own, all: all.into_iter().map(Into::into).collect(), trouble })
    }

    /// The language letters are turned into. The files of the former one go, and the new ones are asked for at once if `direct`
    /// says how they are to come.
    pub fn set_tongue(&self, code: &str, direct: Option<bool>) -> Result<()> {
        Ok(self.client.set_tongue(code, direct)?)
    }

    /// Asks for a language of others, or with `en` for the general package, which also comes with the first language.
    pub fn take_tongue(&self, code: &str, direct: bool) -> Result<()> {
        Ok(self.client.take_tongue(code, direct)?)
    }

    /// With `en` the general package goes.
    pub fn remove_tongue(&self, code: &str) -> Result<()> {
        Ok(self.client.remove_tongue(code)?)
    }

    /// Nothing: letters of this chat are translated only by hand.
    pub fn chat_tongue(&self, chat: i64) -> Result<Option<TongueHeard>> {
        Ok(self.client.chat_tongue(id(chat)?)?.map(Into::into))
    }

    pub fn set_chat_tongue(&self, chat: i64, on: bool) -> Result<()> {
        Ok(self.client.set_chat_tongue(id(chat)?, on)?)
    }

    /// Translates one letter: takes as long as the engine needs, up to some seconds. What comes back is the language that has to
    /// be downloaded first, `en` for the general package.
    pub fn translate(&self, chat: i64, seq: i64) -> Result<Option<String>> {
        Ok(self.client.translate(id(chat)?, seq.cast_unsigned())?)
    }

    pub fn show_original(&self, chat: i64, seq: i64, on: bool) -> Result<()> {
        Ok(self.client.show_original(id(chat)?, seq.cast_unsigned(), on)?)
    }

    /// Puts a reaction, an empty one removes one's own.
    pub fn react(&self, chat: i64, seq: i64, emoji: &str) -> Result<()> {
        Ok(self.client.react(id(chat)?, seq.cast_unsigned(), emoji)?)
    }

    /// Ticks a point of a list or takes our own tick away.
    pub fn tick(&self, chat: i64, seq: i64, point: i32, on: bool) -> Result<()> {
        let point = point.try_into().map_err(|_| ClientError::BadInput)?;
        Ok(self.client.tick(id(chat)?, seq.cast_unsigned(), point, on)?)
    }

    /// Pins a letter to the top of the chat for everybody, or takes it off.
    pub fn pin_letter(&self, chat: i64, seq: i64, on: bool) -> Result<()> {
        Ok(self.client.pin_letter(id(chat)?, seq.cast_unsigned(), on)?)
    }

    /// The pinned letters of a chat in the order they came.
    pub fn pinned(&self, chat: i64) -> Result<Vec<Letter>> {
        Ok(self.client.pinned(id(chat)?)?.into_iter().map(Into::into).collect())
    }

    pub fn send_list(&self, chat: i64, to: Option<i64>, list: Listed) -> Result<()> {
        Ok(self.client.send_list(id(chat)?, to.map(i64::cast_unsigned), &list.into())?)
    }

    /// A list that is being written, as it is now. `None`: there is none.
    pub fn keep_list(&self, chat: i64, list: Option<Listed>) -> Result<()> {
        Ok(self.client.draft_list(id(chat)?, list.map(Into::into))?)
    }

    /// Photos, videos, voices and files of a chat, the earliest first.
    pub fn gallery(&self, chat: i64) -> Result<Vec<Letter>> {
        Ok(self.client.gallery(id(chat)?)?.into_iter().map(Into::into).collect())
    }

    pub fn draft(&self, chat: i64) -> Result<Unsent> {
        Ok(self.client.draft(id(chat)?)?.into())
    }

    pub fn keep_draft(&self, chat: i64, words: Words) -> Result<()> {
        Ok(self.client.set_draft(id(chat)?, words)?)
    }

    /// `to` is the message being answered.
    pub fn send_text(&self, chat: i64, to: Option<i64>, words: Words) -> Result<()> {
        Ok(self.client.answer_text(id(chat)?, to.map(i64::cast_unsigned), words)?)
    }

    /// Sends a place: degrees and the accuracy in metres.
    pub fn send_spot(
        &self,
        chat: i64,
        to: Option<i64>,
        lat: f64,
        lon: f64,
        accuracy: i32,
        once: bool,
    ) -> Result<()> {
        if lat.is_nan() || lon.is_nan() {
            return Err(ClientError::BadInput.into());
        }
        // What is out of range stays out of range, and the core refuses it.
        let whole = |degrees: f64| (degrees * views::DEGREE).round() as i32;
        let accuracy = accuracy.try_into().map_err(|_| ClientError::BadInput)?;
        let spot = Spot { lat: whole(lat), lon: whole(lon), accuracy };
        Ok(self.client.send_spot(id(chat)?, to.map(i64::cast_unsigned), spot, once)?)
    }

    /// The place from the file that `open_once` has opened.
    pub fn place(&self, blob: i64) -> Result<Content> {
        Ok(self.client.spot(blob.cast_unsigned())?.into())
    }

    /// Data about place and camera is removed from the file.
    pub fn send_photo(&self, chat: i64, to: Option<i64>, file: Vec<u8>, once: bool) -> Result<()> {
        let (photo, kind) = prepare_photo(&file)?;
        Ok(self.client.answer_media(id(chat)?, to.map(i64::cast_unsigned), photo, kind, once)?)
    }

    /// The person's own single stickers, if there are any, our sets, and after them those the person has added.
    pub fn sticker_sets(&self) -> Result<Vec<StickerSet>> {
        let set = |shelf: msgr_stickers::Shelf| {
            let one = |(number, about)| fit(shelf.source, number, about);
            StickerSet {
                stickers: shelf.stickers.into_iter().map(one).collect(),
                source: shelf.source.into(),
                name: shelf.name,
                full: shelf.full,
            }
        };
        Ok(msgr_stickers::shelves(&self.client)?.into_iter().map(set).collect())
    }

    /// What can be offered to somebody who has written one emoji and nothing else.
    pub fn matching_stickers(&self, text: &str) -> Result<Vec<StickerFit>> {
        if msgr_emoji::find(text.trim()).is_none() {
            return Ok(Vec::new());
        }
        let shelves = msgr_stickers::shelves(&self.client)?;
        let all = msgr_stickers::matching(&shelves, text).into_iter();
        Ok(all.map(|(source, number, about)| fit(source, number, about.clone())).collect())
    }

    /// A sticker from the panel.
    pub fn sticker_at(&self, place: StickerPlace) -> Result<Arc<Moving>> {
        let (source, number) = (place.source.try_into()?, place.number.cast_unsigned());
        Ok(Moving::new(msgr_stickers::Moving::at(&self.client, source, number)?))
    }

    pub fn send_sticker(&self, chat: i64, to: Option<i64>, place: StickerPlace) -> Result<()> {
        let number = place.number.cast_unsigned();
        let (chat, to) = (id(chat)?, to.map(i64::cast_unsigned));
        Ok(msgr_stickers::send(&self.client, chat, to, place.source.try_into()?, number)?)
    }

    /// The set in a letter.
    pub fn set_in(&self, chat: i64, seq: i64) -> Result<Arc<StickerPack>> {
        Ok(Arc::new(StickerPack(self.client.set_in(id(chat)?, seq.cast_unsigned())?)))
    }

    /// A set that has been added, to be passed on, saved or looked at.
    pub fn kept_set(&self, id: i64) -> Result<Arc<StickerPack>> {
        Ok(Arc::new(StickerPack(self.client.set(id.cast_unsigned())?)))
    }

    /// Decodes every frame of it first: may take a while.
    pub fn add_set(&self, pack: &StickerPack) -> Result<i64> {
        Ok(self.client.add_set(&pack.0)?.cast_signed())
    }

    /// The number under which this set is kept here already.
    pub fn number_of(&self, pack: &StickerPack) -> Result<Option<i64>> {
        Ok(self.client.number_of(&pack.0)?.map(u64::cast_signed))
    }

    pub fn remove_set(&self, id: i64) -> Result<()> {
        Ok(self.client.remove_set(id.cast_unsigned())?)
    }

    pub fn send_set(&self, chat: i64, to: Option<i64>, pack: &StickerPack) -> Result<()> {
        Ok(self.client.send_set(id(chat)?, to.map(i64::cast_unsigned), &pack.0)?)
    }

    /// Makes a sticker of any picture, also of one that moves. Takes a second or two.
    pub fn send_own_sticker(&self, chat: i64, to: Option<i64>, file: &[u8]) -> Result<()> {
        let (file, shape) = msgr_pack::prepare(file).map_err(ClientError::from)?;
        Ok(self.client.answer_media(
            id(chat)?,
            to.map(i64::cast_unsigned),
            file,
            shape.into(),
            false,
        )?)
    }

    /// Somebody's sticker, checked to the last frame.
    pub fn open_sticker(&self, chat: i64, seq: i64) -> Result<Arc<Moving>> {
        let player = self.client.sticker(id(chat)?, seq.cast_unsigned())?;
        Ok(Moving::new(msgr_stickers::Moving::Theirs(player)))
    }

    /// Whether the sticker of a letter is among the person's own ones already.
    pub fn has_sticker(&self, chat: i64, seq: i64) -> Result<bool> {
        Ok(self.client.has_sticker(id(chat)?, seq.cast_unsigned())?)
    }

    /// Adds the sticker of a letter to the person's own ones.
    pub fn add_sticker(&self, chat: i64, seq: i64) -> Result<()> {
        self.client.add_sticker(id(chat)?, seq.cast_unsigned())?;
        Ok(())
    }

    /// Takes one of the person's own stickers away: `number` is the one of its place.
    pub fn remove_sticker(&self, number: i64) -> Result<()> {
        Ok(self.client.remove_my_sticker(number.cast_unsigned())?)
    }

    /// A voice message that waits in the chat from its first second.
    pub fn dictate(&self, chat: i64) -> Result<Arc<Dictation>> {
        let speech = Speech::new()?;
        let blob = self.client.new_file()?;
        let file = Shape::Voice { ms: 0 }.attached(blob.cast_signed(), false);
        self.client.attach(id(chat)?, Some(file))?;
        let state = Mutex::new((speech, 0, Vec::new()));
        Ok(Arc::new(Dictation { client: self.client.clone(), blob, state }))
    }

    /// The recording that waits in the chat, to be sent. The chat may have been hidden since it was asked for.
    pub fn unsent(&self, chat: i64) -> Result<Unsent> {
        Ok(Draft { file: self.client.attached(id(chat)?)?, ..Draft::default() }.into())
    }

    /// Sends the voice message that waits in the chat, from one moment to another.
    pub fn send_voice(
        &self,
        chat: i64,
        to: Option<i64>,
        from_ms: i64,
        to_ms: i64,
        once: bool,
    ) -> Result<()> {
        let chat = id(chat)?;
        let file = self.client.attached(chat)?.ok_or(ClientError::NotFound)?;
        let size = self.client.file_size(file.blob)?;
        let raw = self.client.read_file(file.blob, 0, size)?;
        let ms = |ms: i64| ms.try_into().unwrap_or(if ms < 0 { 0 } else { u32::MAX });
        let (voice, kind) = trim_voice(&raw, ms(from_ms), ms(to_ms))?;
        let (mut ready, to) = (Attached { kind, once, ..file }, to.map(i64::cast_unsigned));
        if voice.len() == raw.len() {
            return Ok(self.client.send_file(chat, to, ready)?);
        }
        // The whole recording waits in the chat until the part has gone.
        ready.blob = self.client.new_file()?;
        let part = ready.blob;
        let written = self.client.write_file(part, 0, &voice);
        self.or_drop(
            part,
            written.and_then(|()| self.client.send_made(chat, to, ready, Some(file.blob))),
        )
    }

    /// An empty file in the database. It disappears at the next start unless a chat takes it.
    pub fn new_file(&self) -> Result<i64> {
        Ok(self.client.new_file()?.cast_signed())
    }

    /// Writes from byte `at`, which may not be past the end.
    pub fn write_file(&self, blob: i64, at: i64, data: &[u8]) -> Result<()> {
        let at = u32::try_from(at).map_err(|_| ClientError::TooLarge)?;
        Ok(self.client.write_file(blob.cast_unsigned(), at, data)?)
    }

    /// Drops everything after byte `size`.
    pub fn cut_file(&self, blob: i64, size: i64) -> Result<()> {
        let size = u32::try_from(size).map_err(|_| ClientError::BadInput)?;
        Ok(self.client.cut_file(blob.cast_unsigned(), size)?)
    }

    /// Up to `len` bytes from byte `at`.
    pub fn read_file(&self, blob: i64, at: i64, len: i32) -> Result<Vec<u8>> {
        let (at, len) = (u32::try_from(at), u32::try_from(len));
        let (Ok(at), Ok(len)) = (at, len) else { return Err(ClientError::BadInput.into()) };
        Ok(self.client.read_file(blob.cast_unsigned(), at, len)?)
    }

    pub fn file_size(&self, blob: i64) -> Result<i64> {
        Ok(self.client.file_size(blob.cast_unsigned())?.into())
    }

    /// Deletes a file that no chat has taken.
    pub fn drop_file(&self, blob: i64) -> Result<()> {
        Ok(self.client.drop_file(blob.cast_unsigned())?)
    }

    /// Leaves a recording waiting in the chat instead of the one that was there; nothing — deletes it.
    #[uniffi::method(default(once = false))]
    pub fn attach(
        &self,
        chat: i64,
        blob: Option<i64>,
        shape: Option<Shape>,
        once: bool,
    ) -> Result<()> {
        let file = shape.zip(blob).map(|(shape, blob)| shape.attached(blob, once));
        Ok(self.client.attach(id(chat)?, file)?)
    }

    /// Whether the recording that waits in the chat goes for one viewing.
    pub fn mark_once(&self, chat: i64, once: bool) -> Result<()> {
        Ok(self.client.mark_once(id(chat)?, once)?)
    }

    /// `of` is the recording this file was made of, if it waits in the chat: it is dropped together with the draft.
    #[uniffi::method(default(of = None))]
    pub fn send_file(
        &self,
        chat: i64,
        to: Option<i64>,
        blob: i64,
        shape: Shape,
        once: bool,
        of: Option<i64>,
    ) -> Result<()> {
        let (file, to) = (shape.attached(blob, once), to.map(i64::cast_unsigned));
        let (blob, of) = (file.blob, of.map(i64::cast_unsigned));
        self.or_drop(blob, self.client.send_made(id(chat)?, to, file, of))
    }

    /// Those who would be shown a story published now.
    pub fn who_sees(&self) -> Result<Arc<Readers>> {
        Ok(Arc::new(Readers(self.client.who_sees()?)))
    }

    /// A story for those of `to` who are still to see our stories.
    pub fn publish_photo(&self, file: Vec<u8>, to: &Readers) -> Result<()> {
        let (photo, kind) = prepare_photo(&file)?;
        Ok(self.client.publish_photo(&photo, kind, &to.0)?)
    }

    /// The same with a circle, or with a video in parts of a minute: all of them or none. `of` as in `send_file`.
    #[uniffi::method(default(of = None))]
    pub fn publish_files(&self, parts: Vec<Part>, to: &Readers, of: Option<i64>) -> Result<()> {
        let all: Vec<_> = parts.into_iter().map(|p| p.shape.attached(p.blob, false)).collect();
        let sent = self.client.publish_all(&all, of.map(i64::cast_unsigned), &to.0);
        if sent.is_err() {
            for file in all {
                let _ = self.client.drop_file(file.blob);
            }
        }
        Ok(sent?)
    }

    /// The stories of the contacts that can be seen now, the oldest first.
    pub fn stories(&self) -> Result<Vec<Story>> {
        Ok(self.client.stories()?.into_iter().map(Into::into).collect())
    }

    pub fn own_stories(&self) -> Result<Vec<Own>> {
        Ok(self.client.my_stories()?.into_iter().map(Into::into).collect())
    }

    /// The person wants to see it: only now it is loaded.
    pub fn open_story(&self, contact: i64, story: Vec<u8>) -> Result<()> {
        Ok(self.client.open_story(id(contact)?, &named(&story)?)?)
    }

    /// It is on the screen: its author will learn who has seen it.
    pub fn watch_story(&self, contact: i64, story: Vec<u8>) -> Result<()> {
        Ok(self.client.watch_story(id(contact)?, &named(&story)?)?)
    }

    /// The answer goes to the chat with the author. A reaction is a single smile.
    pub fn answer_story(
        &self,
        contact: i64,
        story: Vec<u8>,
        words: Words,
        reaction: bool,
    ) -> Result<()> {
        Ok(self.client.answer_story(id(contact)?, &named(&story)?, words, reaction)?)
    }

    pub fn drop_story(&self, seq: i64) -> Result<()> {
        Ok(self.client.drop_story(seq.cast_unsigned())?)
    }

    pub fn rosters(&self) -> Result<Vec<Roster>> {
        Ok(self.client.lists()?.into_iter().map(Into::into).collect())
    }

    /// Makes a list of contacts or changes the one with this number.
    pub fn put_roster(&self, roster: Option<i64>, name: &str, people: Vec<i64>) -> Result<i64> {
        let roster = roster.map(id).transpose()?;
        Ok(self.client.put_list(roster, name, &ids(people)?)?.into())
    }

    pub fn drop_roster(&self, roster: i64) -> Result<()> {
        Ok(self.client.drop_list(id(roster)?)?)
    }

    pub fn audience(&self) -> Result<Audience> {
        let now = self.client.audience()?;
        let all = |ids: Vec<u32>| ids.into_iter().map(Into::into).collect();
        Ok(Audience { all: now.all, people: all(now.people), lists: all(now.lists) })
    }

    /// For the stories published from now on.
    pub fn set_audience(&self, now: Audience) -> Result<()> {
        Ok(self.client.set_audience(now.all, &ids(now.people)?, &ids(now.lists)?)?)
    }

    /// How many people would get a story published now.
    pub fn readers(&self) -> Result<i32> {
        Ok(self.client.readers()?.len().try_into().unwrap_or(i32::MAX))
    }

    pub fn card(&self) -> Result<Card> {
        let card = self.client.card()?;
        Ok(Card { name: card.name, about: card.about, photo: card.photo.map(Into::into) })
    }

    pub fn set_name(&self, text: &str) -> Result<()> {
        Ok(self.client.set_name(text)?)
    }

    pub fn set_about(&self, text: &str) -> Result<()> {
        Ok(self.client.set_about(text)?)
    }

    /// Our photo for the contacts, or none any more.
    pub fn set_photo(&self, file: Option<Vec<u8>>) -> Result<()> {
        Ok(self.client.set_photo(file.as_deref())?)
    }

    /// Opens an attachment for one viewing. After this it cannot be opened again, and `drop_file` ends
    /// the viewing. Returns the number of the file. While we wait for the database, the person may close it.
    pub fn open_once(&self, chat: i64, seq: i64, page: Arc<dyn Watched>) -> Result<i64> {
        Ok(self
            .client
            .open_once_for(id(chat)?, seq.cast_unsigned(), || page.is_shown())?
            .cast_signed())
    }

    /// Bytes that reach everyone in the chat within about five minutes.
    pub fn advised(&self, chat: i64) -> Result<i64> {
        Ok(self.client.advised(id(chat)?)?.into())
    }

    /// Whether a file of this size can go to this chat: asked before the first of several goes.
    pub fn fits(&self, chat: i64, size: i64) -> Result<()> {
        Ok(self.client.fits(id(chat)?, size.try_into().map_err(|_| ClientError::BadInput)?)?)
    }

    /// Deletes a letter on this phone. If it has not arrived yet, it never will.
    pub fn remove_letter(&self, chat: i64, seq: i64) -> Result<()> {
        Ok(self.client.remove_message(id(chat)?, seq.cast_unsigned())?)
    }

    /// Deletes a letter that is still on its way. One that has arrived meanwhile stays.
    pub fn cancel_sending(&self, chat: i64, seq: i64) -> Result<()> {
        Ok(self.client.cancel_sending(id(chat)?, seq.cast_unsigned())?)
    }

    /// Pauses a file that is coming or lets it come.
    pub fn hold(&self, chat: i64, seq: i64, held: bool) -> Result<()> {
        Ok(self.client.hold_file(id(chat)?, seq.cast_unsigned(), held)?)
    }

    /// The file of an attachment as it is: a photo is a JPEG.
    pub fn file(&self, blob: i64) -> Result<Vec<u8>> {
        Ok(self.client.media(blob.cast_unsigned())?.ok_or(ClientError::NotFound)?)
    }

    pub fn pin(&self, chat: i64, on: bool) -> Result<()> {
        Ok(self.client.pin(id(chat)?, on)?)
    }

    /// Hides a chat behind a password of its own; `None` brings it back to the common list.
    pub fn hide(&self, chat: i64, password: Option<String>) -> Result<()> {
        match password.map(Zeroizing::new) {
            Some(password) => self.client.hide(id(chat)?, &password)?,
            None => self.client.unhide(id(chat)?)?,
        }
        Ok(())
    }

    /// How many times the hidden chats were hidden again.
    pub fn veils(&self) -> u64 {
        self.client.veils()
    }

    /// What was typed into the search may turn out to be the password of hidden chats. They stay hidden if that has been done
    /// once more since there were `veils` such times.
    pub fn reveal(&self, typed: String, veils: u64) -> Result<bool> {
        Ok(self.client.reveal_since(&Zeroizing::new(typed), veils)?)
    }

    pub fn conceal(&self) -> bool {
        self.client.conceal()
    }

    /// The chats that are hidden right now, for `drop_hidden` and not for the screen.
    pub fn veiled(&self) -> Result<Vec<i64>> {
        Ok(self.client.veiled()?.into_iter().map(i64::from).collect())
    }

    pub fn drop_hidden(&self, chats: Vec<i64>) -> Result<()> {
        Ok(self.client.drop_hidden(&ids(chats)?)?)
    }

    /// Messages with these words, new ones first; without `chat`, in all chats that are visible now.
    pub fn search(&self, words: &str, chat: Option<i64>) -> Result<Vec<Finding>> {
        let found = self.client.search(words, chat.map(id).transpose()?)?;
        Ok(found.into_iter().map(Into::into).collect())
    }

    /// How many of the last messages have to be read to see this one.
    pub fn depth(&self, chat: i64, seq: i64) -> Result<i32> {
        let depth = self.client.depth(id(chat)?, seq.cast_unsigned())?;
        Ok(depth.try_into().unwrap_or(i32::MAX))
    }

    pub fn photo(&self, blob: i64) -> Result<Picture> {
        let file = self.client.media(blob.cast_unsigned())?.ok_or(ClientError::NotFound)?;
        Ok(open_photo(&file)?.into())
    }

    /// The same, but no side is longer than `side`: many of them are in memory at once.
    pub fn small_photo(&self, blob: i64, side: i32) -> Result<Picture> {
        let file = self.client.media(blob.cast_unsigned())?.ok_or(ClientError::NotFound)?;
        Ok(preview_photo(&file, side.unsigned_abs().max(1))?.into())
    }

    pub fn voice(&self, blob: i64) -> Result<Vec<u8>> {
        let blob = blob.cast_unsigned();
        let size = self.client.file_size(blob)?;
        if size as usize > SMALL {
            return Err(ClientError::TooLarge.into());
        }
        let whole = match self.client.media(blob)? {
            Some(whole) => whole,
            // A recording that waits in the chat may end in the middle of a frame.
            None => trim_voice(&self.client.read_file(blob, 0, size)?, 0, u32::MAX)?.0,
        };
        let samples = decode_voice(&whole)?;
        Ok(samples.iter().flat_map(|s| s.to_le_bytes()).collect())
    }

    pub fn invite(&self, name: &str) -> Result<Invitation> {
        let (contact, link) = self.client.invite(name)?;
        Ok(Invitation { contact: contact.into(), link: link.to_string() })
    }

    /// An invitation to be shown on the screen: the code in it changes every half a minute.
    pub fn live_code(&self, contact: i64, link: &str) -> Result<String> {
        Ok(self.client.live_code(id(contact)?, link)?.to_string())
    }

    /// `seen` means our camera has just taken the code, it was not sent and not found in a picture.
    pub fn join(&self, link: &str, name: &str, seen: bool) -> Result<i64> {
        let join = if seen { Client::meet } else { Client::join };
        Ok(join(&self.client, link, name)?.into())
    }

    /// The security code to be shown on the screen.
    pub fn safety_mark(&self, contact: i64) -> Result<Option<String>> {
        Ok(self.client.safety_mark(id(contact)?)?)
    }

    /// Compares the code taken from the other person's screen with our own and remembers the result.
    pub fn compare(&self, contact: i64, scanned: &str) -> Result<bool> {
        Ok(self.client.compare(id(contact)?, scanned)?)
    }

    pub fn rename(&self, contact: i64, name: &str) -> Result<()> {
        Ok(self.client.rename(id(contact)?, name)?)
    }

    pub fn safety_code(&self, contact: i64) -> Result<Option<String>> {
        Ok(self.client.safety_code(id(contact)?)?)
    }

    pub fn verify(&self, contact: i64, verified: bool) -> Result<()> {
        Ok(self.client.set_verified(id(contact)?, verified)?)
    }

    /// A person from a group becomes an ordinary contact.
    pub fn show_contact(&self, contact: i64) -> Result<()> {
        Ok(self.client.show_contact(id(contact)?)?)
    }

    pub fn remove_contact(&self, contact: i64) -> Result<()> {
        Ok(self.client.remove_contact(id(contact)?)?)
    }

    /// Shows nothing from this person any more, in common groups either, or shows them again. They are not told.
    pub fn block(&self, contact: i64, on: bool) -> Result<()> {
        Ok(self.client.block(id(contact)?, on)?)
    }

    /// The same for a member of a group.
    pub fn block_member(&self, peer: Vec<u8>, on: bool) -> Result<()> {
        let peer = Bytes(peer.try_into().map_err(|_| ClientError::NotFound)?);
        Ok(self.client.block_person(&peer, on)?)
    }

    /// Everybody who is blocked, the last one first.
    pub fn blocked(&self) -> Result<Vec<Blocked>> {
        Ok(self.client.blocked()?.into_iter().map(Into::into).collect())
    }

    /// Common groups: while there are any, the link to a removed person remains.
    pub fn shared_groups(&self, contact: i64) -> Result<Vec<String>> {
        Ok(self.client.shared_groups(id(contact)?)?)
    }

    pub fn my_name(&self) -> Result<Option<String>> {
        Ok(self.client.my_name()?)
    }

    pub fn create_group(&self, name: &str, me: &str) -> Result<i64> {
        Ok(self.client.create_group(name, me)?.into())
    }

    pub fn call_to_group(&self, group: i64, contact: i64) -> Result<()> {
        Ok(self.client.invite_to_group(id(group)?, id(contact)?)?)
    }

    pub fn join_group(&self, group: i64, me: &str) -> Result<()> {
        Ok(self.client.join_group(id(group)?, me)?)
    }

    /// The list came back from a backup, and the leader says that it is right.
    pub fn confirm_group(&self, group: i64) -> Result<()> {
        Ok(self.client.confirm_group(id(group)?)?)
    }

    pub fn leave_group(&self, group: i64) -> Result<()> {
        Ok(self.client.leave_group(id(group)?)?)
    }

    /// Turns an invitation down. `true` — nothing is left of it, otherwise the conversation from before stays.
    pub fn decline_group(&self, group: i64) -> Result<bool> {
        Ok(self.client.decline_group(id(group)?)?)
    }

    pub fn remove_group(&self, group: i64) -> Result<()> {
        Ok(self.client.remove_group(id(group)?)?)
    }

    pub fn remove_member(&self, group: i64, peer: Vec<u8>) -> Result<()> {
        let peer = Bytes(peer.try_into().map_err(|_| ClientError::NotFound)?);
        Ok(self.client.remove_member(id(group)?, &peer)?)
    }

    pub fn create_channel(&self, name: &str) -> Result<i64> {
        Ok(self.client.create_channel(name)?.into())
    }

    pub fn follow(&self, link: &str) -> Result<i64> {
        Ok(self.client.follow_channel(link)?.into())
    }

    /// Lets the readers of our channel react or takes it back.
    pub fn set_channel_reactions(&self, channel: i64, on: bool) -> Result<()> {
        Ok(self.client.set_channel_reactions(id(channel)?, on)?)
    }

    pub fn remove_channel(&self, channel: i64) -> Result<()> {
        Ok(self.client.remove_channel(id(channel)?)?)
    }

    pub fn network(&self) -> Result<Network> {
        let (rules, (mailbox, direct)) = (self.client.rules()?, self.client.addresses()?);
        Ok(Network {
            bridges: rules.bridges.join("\n"),
            only_bridges: rules.only_bridges,
            avoid_entry: codes(&rules.avoid_entry),
            mailbox: mailbox.map_or_else(String::new, |m| m.to_string()),
            direct,
            cover: rules.cover,
        })
    }

    /// Returns the disguises for which this build has no program.
    pub fn set_network(&self, new: Network) -> Result<Vec<String>> {
        let typed = new.bridges.trim();
        let bridges = if typed.is_empty() { Vec::new() } else { parse_bridges(typed)? };
        let lacking = missing(&bridges);
        let rules = Rules {
            bridges,
            only_bridges: new.only_bridges,
            avoid_entry: parse_countries(&new.avoid_entry.join(" "))?,
            cover: new.cover,
        };
        self.client.set_network(rules, Some(new.mailbox.trim()), new.direct)?;
        Ok(lacking)
    }

    pub fn set_offline(&self, on: bool) -> Result<()> {
        Ok(self.client.set_offline(on)?)
    }

    /// Permission for people nearby to use our internet.
    pub fn set_share(&self, on: bool) -> Result<()> {
        Ok(self.client.set_share(on)?)
    }

    /// A copy of the whole database that only the 24 words can open. Written to a file: it would not fit in memory.
    pub fn export_backup(&self, to: &str) -> Result<()> {
        Ok(self.client.export_backup(Path::new(to))?)
    }

    pub fn export_letters(&self) -> Result<Vec<u8>> {
        Ok(self.client.export_bundle()?)
    }

    pub fn import_letters(&self, file: &str) -> Result<Exchanged> {
        let done = self.client.import_file(Path::new(file))?;
        Ok(exchanged(done.own, done.carried, done.given))
    }

    /// Our name for the people nearby. It changes, so the one on the air is to be checked from time to time.
    pub fn nearby_name(&self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.client.nearby_name()?))
    }

    /// There are other people around now: for them we are somebody new.
    pub fn move_on(&self) {
        self.client.move_on();
    }

    /// How many conversations there have been over this network interface.
    pub fn talks(&self, line: &str) -> u64 {
        self.client.talks(line)
    }

    /// We hear the Bluetooth beacon of a neighbour. `true` — it is time to come to them.
    pub fn hears(&self, peer: u64) -> bool {
        self.client.hears(Near::Bluetooth, peer.to_be_bytes())
    }

    /// An exchange over a Bluetooth channel: `socket` is the end of a pair that the app has joined to the radio. We
    /// make a copy of it: the app closes its own once this has returned.
    pub fn exchange(&self, socket: i32, initiator: bool) -> Result<Exchanged> {
        let stream = views::adopt(socket).map_err(|_| ClientError::NoNetwork)?;
        // The lock is released at once: locking must not wait for the end of the exchange.
        let handle = {
            let runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            runtime.as_ref().map(|r| r.handle().clone()).ok_or(ClientError::NoNetwork)?
        };
        let done = handle.block_on(async {
            let stream =
                tokio::net::UnixStream::from_std(stream).map_err(|_| ClientError::NoNetwork)?;
            let meeting =
                tokio::time::timeout(MEETING, self.client.sync(stream, Near::Bluetooth, initiator));
            meeting.await.map_err(|_| ClientError::NoNetwork)?
        })?;
        Ok(exchanged(done.own, done.carried, done.given))
    }

    pub fn words(&self, password: String) -> Result<String> {
        let password = Zeroizing::new(password);
        Ok(self.client.words(&password)?.to_string())
    }

    pub fn check_password(&self, password: String) -> Result<()> {
        Ok(self.client.check_password(&Zeroizing::new(password))?)
    }

    pub fn change_password(&self, old: String, new: String) -> Result<()> {
        let (old, new) = (Zeroizing::new(old), Zeroizing::new(new));
        Ok(self.client.change_password(&old, &new)?)
    }

    /// The password that erases the database instead of logging in and opens a new identity. `None` removes it.
    pub fn set_duress(&self, password: String, duress: Option<String>) -> Result<()> {
        let (password, duress) = (Zeroizing::new(password), duress.map(Zeroizing::new));
        Ok(self.client.set_duress(&password, duress.as_deref().map(String::as_str))?)
    }

    pub fn has_duress(&self) -> Result<bool> {
        Ok(self.client.has_duress()?)
    }

    /// The login was made with that password: it is time to forget all the app remembers about the old database.
    pub fn replaced(&self) -> bool {
        self.client.replaced()
    }
}

impl Session {
    /// What has been made for a letter that did not go is needed by nobody. What a chat holds stays.
    fn or_drop(&self, blob: u64, sent: std::result::Result<(), ClientError>) -> Result<()> {
        if sent.is_err() {
            let _ = self.client.drop_file(blob);
        }
        Ok(sent?)
    }

    fn replace(path: &str, password: &str, seed: &Seed, copy: Option<&Path>) -> Result<Arc<Self>> {
        // Everything that may fail goes before the old database is set aside.
        let threads = threads()?;
        let replace = || Client::replace(Path::new(path), password, seed, copy, options());
        Ok(Self::start(once_closed(replace)?, threads))
    }

    fn start(client: Client, runtime: Runtime) -> Arc<Self> {
        let client = Arc::new(client);
        let run = client.clone();
        runtime.spawn(async move { run.run().await });
        Arc::new(Self { client, runtime: Mutex::new(Some(runtime)) })
    }
}

fn options() -> Options {
    #[cfg(target_os = "ios")]
    disguise::take();
    let own = Options { nameless: msgr_words::nameless, ..Options::default() };
    // Our own tests never go out to the real network, whatever they were started with.
    #[cfg(all(test, feature = "testnet"))]
    let own = {
        let lab = std::env::temp_dir().join(format!("msgr-bridge-{}-lab", std::process::id()));
        let _ = std::fs::create_dir_all(&lab);
        Options { net: Some(msgr_net::net::Net::Local(msgr_net::local::Local::new(lab))), ..own }
    };
    own
}

fn threads() -> Result<Runtime> {
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    // Two threads are enough for a phone: there is no heavy computation here, and every thread holds memory.
    let runtime = runtime.worker_threads(2).enable_all().build();
    Ok(runtime.map_err(|_| ClientError::Internal)?)
}

fn exchanged(own: usize, carried: usize, given: usize) -> Exchanged {
    let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
    Exchanged { own: count(own), carried: count(carried), given: count(given) }
}

#[cfg(all(test, feature = "testnet"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    #[cfg(feature = "testnet")]
    use crate::views::Turned;

    const PASSWORD: &str = "пароль подлиннее";

    fn place(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("msgr-bridge-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create(db: &Path, password: &str, words: Option<&str>) -> Result<Arc<Session>> {
        Session::create(db.display().to_string(), password.into(), words.map(Into::into))
    }

    #[test]
    fn failed_creation_keeps_the_old_base() {
        let dir = place("aside");
        let short = dir.join("messages");
        let first = create(&short, PASSWORD, None).unwrap();
        first.lock();
        drop(first);
        assert!(create(&short, PASSWORD, Some("это не слова")).is_err());
        // A database with such a name can be set aside, but a new one cannot be created: the temporary name is longer than 255.
        let long = dir.join("m".repeat(240));
        std::fs::rename(&short, &long).unwrap();
        assert!(create(&long, PASSWORD, None).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let back = Session::unlock(long.display().to_string(), PASSWORD.into()).unwrap();
        back.lock();
        drop(back);

        std::fs::rename(&long, &short).unwrap();
        let second = create(&short, PASSWORD, None).unwrap();
        assert!(dir.join("messages.old1").exists());
        second.lock();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_backup_replaces_the_base_only_if_it_opens() {
        let dir = place("backup");
        let (db, copy) = (dir.join("messages"), dir.join("copy").display().to_string());
        let first = create(&db, PASSWORD, None).unwrap();
        let words = first.words(PASSWORD.into()).unwrap();
        let chat = first.create_group("Поход", "Анна").unwrap();
        first.pin(chat, true).unwrap();
        first.export_backup(&copy).unwrap();
        first.lock();
        drop(first);
        let restore = |words: &str| {
            let (path, words) = (db.display().to_string(), words.to_owned());
            Session::restore(path, PASSWORD.into(), words, copy.clone())
        };
        let other = Seed::generate().unwrap().words().unwrap();
        assert!(matches!(restore(&other), Err(Trouble::Said(_))));
        assert!(db.exists() && !dir.join("messages.old1").exists());
        let back = restore(&words).unwrap();
        let groups = back.groups().unwrap();
        assert!(groups[0].name == "Поход" && groups[0].pinned);
        assert!(dir.join("messages.old1").exists());
        back.lock();
        drop(back);
        destroy(&db.display().to_string()).unwrap();
        let left = std::fs::read_dir(&dir).unwrap().flatten().map(|file| file.file_name());
        let left: Vec<_> =
            left.filter(|name| name.to_string_lossy().contains("messages")).collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "testnet")]
    #[test]
    fn a_letter_comes_in_the_language_of_the_person() {
        let dir = place("tongues");
        let (ours, theirs) = (
            create(&dir.join("messages"), PASSWORD, None),
            create(&dir.join("other"), PASSWORD, None),
        );
        let (ours, theirs) = (ours.unwrap(), theirs.unwrap());
        let until = |what: &str, ready: &dyn Fn() -> bool| {
            let begun = std::time::Instant::now();
            while !ready() {
                assert!(begun.elapsed() < Duration::from_secs(60), "{what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        assert!(ours.tongue_offers().iter().any(|o| o.code == "cs" && o.read == Some(600_000)));
        ours.speaks(vec!["kk-KZ".into(), "ru-RU".into()]);
        assert!(ours.tongues().unwrap().own.is_none() && ours.near_tongues()[0] == "ru");
        ours.set_tongue("ru", None).unwrap();
        assert!(ours.take_tongue("xx", false).is_err());
        ours.take_tongue("cs", true).unwrap();
        until("the languages", &|| ours.tongues().unwrap().all.iter().all(|t| t.ready));
        let here = ours.tongues().unwrap();
        assert!(here.own.as_deref() == Some("ru") && here.all.len() == 2 && here.trouble.is_none());
        let link = ours.invite("Petr").unwrap();
        let back = theirs.join(&link.link, "Аня", false).unwrap();
        until("they know each other", &|| theirs.contacts().unwrap()[0].confirmed);
        let words = Words { text: "Ahoj, jak se máš?".into(), marks: Vec::new() };
        theirs.send_text(back, None, words).unwrap();
        let last = || ours.messages(link.contact, 1).unwrap().pop();
        let text = || match last().unwrap().content {
            Content::Text { words, .. } => words.text,
            _ => String::new(),
        };
        until("the letter", &|| last().is_some_and(|l| !l.outgoing && text().starts_with("Ahoj")));
        let seq = last().unwrap().seq;
        assert!(ours.translate(link.contact, seq).unwrap().is_none());
        assert!(
            text() == "Привет, как дела?" && matches!(last().unwrap().turned, Turned::Translated)
        );
        ours.show_original(link.contact, seq, true).unwrap();
        assert!(text().starts_with("Ahoj") && matches!(last().unwrap().turned, Turned::Original));
        ours.show_original(link.contact, seq, false).unwrap();
        let newest = ours.newest(link.contact).unwrap().unwrap();
        assert!(
            matches!(newest.content, Content::Text { words, .. } if words.text.starts_with("Ahoj"))
        );
        assert!(ours.chat_tongue(link.contact).unwrap().is_none());
        ours.set_chat_tongue(link.contact, true).unwrap();
        ours.remove_tongue("cs").unwrap();
        let heard = ours.chat_tongue(link.contact).unwrap().unwrap();
        assert_eq!((heard.language.as_deref(), heard.missing.as_deref()), (Some("cs"), Some("cs")));
        ours.block(link.contact, true).unwrap();
        let blocked = ours.blocked().unwrap().pop().unwrap();
        assert_eq!(blocked.name, "Petr");
        assert!(ours.block_member(vec![1], false).is_err());
        ours.block_member(blocked.peer, false).unwrap();
        assert!(ours.blocked().unwrap().is_empty());
        for session in [ours, theirs] {
            session.lock();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stickers_and_emoji_come_to_the_screen() {
        let dir = place("stickers");
        let session = create(&dir.join("messages"), PASSWORD, None).unwrap();
        let chat = session.invite("Анна").unwrap().contact;
        let last = || session.messages(chat, 1).unwrap().remove(0);
        let at = |set, number| StickerPlace { source: Source::Ours { set }, number };
        session.send_sticker(chat, None, at(0, 19)).unwrap();
        let Content::Sticker { set: 0, number: 19, emoji } = last().content else { panic!() };
        let sets = session.sticker_sets().unwrap();
        assert_eq!((sets.len(), sets[0].stickers[19].about.name.as_str()), (6, "Please"));
        assert_eq!(sticker_name(0, 19).as_deref(), Some("Please"));
        assert_eq!(emoji, sets[0].stickers[19].about.emoji[0]);
        let fits = |text: &str| {
            let found = session.matching_stickers(text).unwrap().into_iter();
            found.map(|f| (f.place.source, f.place.number)).collect::<Vec<_>>()
        };
        assert!(fits("🥺").contains(&(Source::Ours { set: 0 }, 19)) && fits("ну 🥺").is_empty());
        assert!(session.send_sticker(chat, None, at(6, 0)).is_err());
        assert!(session.sticker_at(at(5, 0)).unwrap().still(64).is_some());
        let ours = our_sticker(0, 0).unwrap();
        let still = ours.still(64).unwrap();
        assert_eq!((still.picture.rgba.len(), still.ms), (64 * 64 * 4, 0));
        assert!(ours.next(64).unwrap().ms > 0 && our_sticker(-1, 0).is_none());

        let mut png = std::io::Cursor::new(Vec::new());
        let picture = image::RgbaImage::from_pixel(90, 70, image::Rgba([9, 200, 9, 255]));
        picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
        session.send_own_sticker(chat, None, png.get_ref()).unwrap();
        let Content::OwnSticker { width: 90, height: 70, ms: 0, ready: true, .. } = last().content
        else {
            panic!()
        };
        let theirs = session.open_sticker(chat, last().seq).unwrap();
        assert_eq!(theirs.still(320).unwrap().picture.width, 90);
        assert!(session.send_own_sticker(chat, None, b"GIF89a").is_err());

        let named = msgr_pack::Sticker { word: "Green".into(), emoji: vec!["🥺".into()] };
        let picture = msgr_pack::prepare(png.get_ref()).unwrap().0;
        let file = msgr_pack::Set::write("Plain", &[(named, picture)]).unwrap();
        let pack = open_pack(None, file.clone()).unwrap();
        let PackFile { name, bytes } = pack.file();
        assert!(
            name.starts_with(&pack.full())
                && bytes == file
                && file.len() < heaviest_pack() as usize
        );
        assert!(open_pack(Some(name.replace("__", "__0")), file).is_err(), "other digits");
        session.send_set(chat, None, &pack).unwrap();
        let Content::Pack { name, count: 1, ready: true, .. } = last().content else { panic!() };
        let sent = session.set_in(chat, last().seq).unwrap();
        assert!(name == "Plain" && sent.full() == pack.full() && sent.open(1).is_none());
        let id = session.add_set(&sent).unwrap();
        assert!(session.number_of(&pack).unwrap() == Some(id));
        let place = || StickerPlace { source: Source::Kept { id }, number: 0 };
        assert!(fits("🥺").contains(&(Source::Kept { id }, 0)));
        assert_eq!(session.sticker_at(place()).unwrap().still(320).unwrap().picture.width, 90);
        session.send_sticker(chat, None, place()).unwrap();
        assert!(matches!(last().content, Content::OwnSticker { width: 90, .. }));
        assert_eq!(session.kept_set(id).unwrap().stickers()[0].name, "Green");
        session.remove_set(id).unwrap();
        assert!(session.kept_set(id).is_err() && session.sticker_sets().unwrap().len() == 6);

        assert!(!session.has_sticker(chat, last().seq).unwrap());
        session.add_sticker(chat, last().seq).unwrap();
        assert!(session.has_sticker(chat, last().seq).unwrap());
        let mine = || session.sticker_sets().unwrap().remove(0);
        let StickerPlace { source: Source::Mine, number } = mine().stickers.remove(0).place else {
            panic!()
        };
        let place = || StickerPlace { source: Source::Mine, number };
        assert_eq!(session.sticker_at(place()).unwrap().still(320).unwrap().picture.width, 90);
        session.send_sticker(chat, None, place()).unwrap();
        assert!(matches!(last().content, Content::OwnSticker { width: 90, .. }));
        session.remove_sticker(number).unwrap();
        assert!(matches!(mine().source, Source::Ours { set: 0 }));
        session.lock();
        let _ = std::fs::remove_dir_all(dir);

        let all = all_smiles("ru");
        assert_eq!((all.len(), all[0].name.as_str()), (9, "Смайлики и эмоции"));
        assert!(find_smiles("фейспалм").contains(&"🤦".to_owned()));
    }

    #[test]
    fn foreign_socket_is_copied_not_taken() {
        use std::os::fd::AsRawFd;
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(views::adopt(a.as_raw_fd()).unwrap());
        // Our end has closed, the other one is alive.
        std::io::Write::write_all(&mut &a, b"1").unwrap();
        std::io::Read::read_exact(&mut &b, &mut [0]).unwrap();
        assert!(views::adopt(-1).is_err());
    }
}
