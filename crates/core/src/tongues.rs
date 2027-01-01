//! Translation of letters on the device. The person names a language of their own and downloads those of the others;
//! the files come through Tor, or directly if the person wants it so, and lie in the database. What was made of a letter lies in the letter itself.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use msgr_net::crypto::Sha256;
use msgr_net::net::State;
use msgr_net::web;
pub use msgr_translate::Language;
use msgr_translate::{Catalogue, Engine, MIDDLE, guess, way};
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;

use crate::client::{Client, ClientError, Event, Result};
use crate::db::{DbError, Tx};
use crate::files::{self, Blob, PIECE};
use crate::model::{self as m, Body, Corner, Message, Part, Settings, Tongue, Translation};
use crate::styled::{HIDDEN, Style, Styled, links};

/// Our copy of the models (`tools/mirror.py`): the servers of Firefox are not there for other programs.
const SITE: &str = "huggingface.co";
const PLACE: &str = "/pwn-all/pwnger-translator/resolve/main";
/// An exit of Tor that the site turns away for the many who come from it is changed for another one at once.
const EXITS: usize = 3;
/// This much at a time goes from the network into the database.
const PORTION: usize = 4 * PIECE;
/// A connection that brings nothing for so long is given up.
const STALL: Duration = Duration::from_secs(60);
const PAUSES: (Duration, Duration) = (Duration::from_secs(5), Duration::from_secs(600));
/// Without letters to translate the engines leave the memory: each takes about 60 MB.
const IDLE: Duration = Duration::from_secs(30);
/// A longer letter is translated only when the person asks: it would keep the processor busy for too long.
const AUTO: usize = 2048;
/// The same in pieces of words: a letter of `AUTO` bytes has about 540 of them, and one of nonsense 1900 that would take a
/// minute and a half. Nobody is to spend another's battery with such letters.
const WORK: usize = 800;
/// So many of the last letters are translated at once when a chat is given a language.
const RECENT: usize = 20;

/// So many engines at most: the way from the language of somebody else and the one into that of the person.
const WAYS: usize = 2;

#[derive(Default)]
pub(crate) struct Translator {
    /// There is something to download.
    asked: Notify,
    /// A letter of a chat with a language is on the screen.
    seen: Notify,
    /// The chat and its letters, the next one last.
    queue: Mutex<(u32, Vec<u64>)>,
    engines: Mutex<Vec<(String, Engine)>>,
    trouble: Mutex<Option<ClientError>>,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Translator {
    /// Nobody looks at letters any more.
    pub(crate) fn rest(&self) {
        *lock(&self.queue) = (0, Vec::new());
    }

    fn next(&self) -> Option<(u32, u64)> {
        let mut queue = lock(&self.queue);
        Some((queue.0, queue.1.pop()?))
    }
}

/// A language that can be had, and how many bytes it takes: to read it, and to have letters turned into it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Offer {
    pub code: String,
    pub name: String,
    pub read: Option<u32>,
    pub own: Option<u32>,
}

/// A language that is here or on its way.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Had {
    pub code: String,
    pub name: String,
    /// Letters are turned into it.
    pub own: bool,
    pub size: u32,
    pub got: u32,
    pub ready: bool,
    /// Its files come past Tor.
    pub direct: bool,
}

impl Client {
    fn catalogue(&self) -> Catalogue {
        self.net.languages().map_or_else(Catalogue::default, |list| Catalogue::read(&list))
    }

    /// All languages there are.
    pub fn languages(&self) -> Vec<Offer> {
        let all = self.catalogue();
        let size = |from: &str, to: &str| {
            if from == to { Some(0) } else { all.size(from, to) }
        };
        let offer = |Language { code, name }: &Language| Offer {
            read: size(code, MIDDLE),
            own: size(MIDDLE, code),
            code: code.clone(),
            name: name.clone(),
        };
        all.languages.iter().map(offer).collect()
    }

    /// The language of the person, and the files that are here. Of English as one's own there are none.
    pub fn tongues(&self) -> Result<(Option<String>, Vec<Had>)> {
        let own = self.settings()?.tongue;
        let names = self.catalogue().languages;
        let all: Vec<(Vec<u8>, Tongue)> = self.db.scan(&m::tongues())?;
        let had = all.into_iter().filter_map(|(key, tongue)| {
            let way = String::from_utf8_lossy(key.get(1..)?).into_owned();
            let (from, to) = way.split_once(' ')?;
            let code = if from == MIDDLE { to } else { from };
            let name = names.iter().find(|l| l.code == code).map_or(code, |l| &l.name);
            let got = |part: &Part| {
                let here = self.db.get::<Blob>(&m::blob(part.blob)).ok()??;
                Some(here.size)
            };
            Some(Had {
                own: from == MIDDLE,
                size: tongue.files.iter().map(|part| part.file.size).sum(),
                got: tongue.files.iter().filter_map(got).sum(),
                ready: tongue.ready(),
                direct: tongue.direct,
                code: code.to_owned(),
                name: name.to_owned(),
            })
        });
        let mut had: Vec<Had> = had.collect();
        had.sort_by_key(|had| (!had.own, had.name.to_lowercase()));
        Ok((own, had))
    }

    /// Languages that a chat may be said to be in, those still on their way too. English needs no files of its own.
    pub fn readable(&self) -> Result<Vec<Language>> {
        let (own, had) = self.tongues()?;
        let Some(own) = own else { return Ok(Vec::new()) };
        let mut all: Vec<Language> = had
            .into_iter()
            .filter(|had| !had.own && had.code != own)
            .map(|Had { code, name, .. }| Language { code, name })
            .collect();
        if own != MIDDLE {
            all.extend(self.catalogue().languages.into_iter().filter(|l| l.code == MIDDLE));
        }
        Ok(all)
    }

    /// Why the files are not coming, if it is not for want of a network.
    pub fn tongue_trouble(&self) -> Option<ClientError> {
        *lock(&self.translator.trouble)
    }

    /// The language letters are turned into. Its files are asked for, through Tor or `direct`, and those of the former one go.
    pub fn set_tongue(&self, code: Option<&str>, direct: bool) -> Result<()> {
        let all = self.catalogue();
        self.db.write(|t| {
            let mut s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
            let before = std::mem::replace(&mut s.tongue, code.map(str::to_owned));
            if let Some(before) = before.filter(|before| Some(&**before) != code) {
                drop_way(t, &way(MIDDLE, &before))?;
            }
            if let Some(code) = code.filter(|code| *code != MIDDLE) {
                want(t, &all, &way(MIDDLE, code), direct)?;
            }
            Ok::<_, ClientError>(t.put(m::SETTINGS, &s)?)
        })?;
        self.retongue();
        Ok(())
    }

    /// Asks for a language of others, through Tor or `direct`.
    pub fn add_tongue(&self, code: &str, direct: bool) -> Result<()> {
        let all = self.catalogue();
        self.db.write(|t| want(t, &all, &way(code, MIDDLE), direct))?;
        self.retongue();
        Ok(())
    }

    /// Its files go, and the chats that had it have none.
    pub fn remove_tongue(&self, code: &str) -> Result<()> {
        self.db.write(|t| {
            for (key, corner) in t.scan::<Corner>(&m::corners())? {
                if corner.tongue.as_ref().is_some_and(|(tongue, _)| tongue == code) {
                    t.put(&key, &Corner { tongue: None, ..corner })?;
                }
            }
            drop_way(t, &way(code, MIDDLE))
        })?;
        self.retongue();
        self.emit(Event::Contacts);
        Ok(())
    }

    fn retongue(&self) {
        *lock(&self.translator.trouble) = None;
        self.translator.asked.notify_one();
        self.emit(Event::Languages);
    }

    /// The language whose letters are translated in this chat as they come on the screen.
    pub fn chat_tongue(&self, chat: u32) -> Result<Option<String>> {
        let corner: Option<Corner> = self.db.get(&m::corner(chat))?;
        Ok(corner.and_then(|corner| corner.tongue).map(|(tongue, _)| tongue))
    }

    /// The last letters are translated at once, older ones only by hand: looking through a long chat would keep the processor
    /// busy for minutes.
    pub fn set_chat_tongue(&self, chat: u32, code: Option<&str>) -> Result<()> {
        let recent = self.messages(chat, RECENT)?;
        let first = recent.iter().map(|msg| msg.seq).min().unwrap_or_default();
        self.change_corner(chat, |corner| corner.tongue = code.map(|code| (code.into(), first)))?;
        self.wish(chat, recent.iter().map(|msg| msg.seq));
        Ok(())
    }

    /// These letters are on the screen, the newest are looked at first.
    pub(crate) fn wish(&self, chat: u32, letters: impl Iterator<Item = u64>) {
        if let Ok(Some(Corner { tongue: Some((_, first)), .. })) = self.db.get(&m::corner(chat)) {
            let mut all: Vec<u64> = letters.filter(|seq| *seq >= first).collect();
            all.sort_unstable();
            *lock(&self.translator.queue) = (chat, all);
            self.translator.seen.notify_one();
        }
    }

    /// The person wants this letter in their own language. Takes as long as the engine needs.
    pub fn translate(&self, chat: u32, seq: u64) -> Result<()> {
        let done = self.turn(chat, seq, true);
        // The engines are to leave the memory some time later.
        self.translator.seen.notify_one();
        done
    }

    /// A translated letter as it came, or translated again.
    pub fn show_original(&self, chat: u32, seq: u64, on: bool) -> Result<()> {
        self.shown(chat)?;
        self.db.write(|t| {
            let key = m::message(chat, seq);
            let mut msg: Message = t.get(&key)?.ok_or(ClientError::NotFound)?;
            msg.translation.as_mut().ok_or(ClientError::NotFound)?.original = on;
            Ok::<_, ClientError>(t.put(&key, &msg)?)
        })?;
        self.emit(Event::Messages(chat));
        Ok(())
    }

    fn turn(&self, chat: u32, seq: u64, asked: bool) -> Result<()> {
        self.shown(chat)?;
        let msg: Message = self.db.get(&m::message(chat, seq))?.ok_or(ClientError::NotFound)?;
        let Body::Text(text) = &msg.body else { return Ok(()) };
        let (own, had) = self.tongues()?;
        let (own, usual) = (own.ok_or(ClientError::NoLanguage)?, self.chat_tongue(chat)?);
        let done =
            |t: &Translation| t.to == own && (t.text.is_some() || Some(&t.from) == usual.as_ref());
        let long = text.raw().len() > AUTO;
        if msg.outgoing || !asked && (long || msg.translation.as_ref().is_some_and(done)) {
            return Ok(());
        }
        if asked && msg.translation.as_ref().is_some_and(|t| t.text.is_some() && t.to == own) {
            return self.show_original(chat, seq, false);
        }
        let parts = parts(text);
        let words = parts.iter().filter(|part| part.words).map(Piece::plain);
        let words = words.collect::<Vec<_>>().join(" ");
        let others: Vec<&str> =
            had.iter().filter(|had| !had.own && had.ready).map(|had| &*had.code).collect();
        let usual = usual.filter(|code| code == MIDDLE || others.contains(&&**code));
        let from = guess(&words, &own, usual.as_deref(), &others);
        if asked && from.is_none() {
            return Err(ClientError::NoLanguage);
        }
        let still = || asked || lock(&self.translator.queue).0 == chat;
        let made = match from {
            Some(from) => match self.render(&parts, from, &own, asked, still)? {
                Some(made) => Some(made).filter(|made| made.plain() != text.plain()),
                None => return Ok(()),
            },
            None => None,
        };
        let from = from.or(usual.as_deref()).unwrap_or_default().to_owned();
        let shows = made.is_some();
        let translation = Translation { from, to: own, text: made, original: false };
        self.shown(chat)?;
        self.db.write(|t| {
            // It may have been deleted or have disappeared.
            let key = m::message(chat, seq);
            let now: Message = t.get(&key)?.ok_or(ClientError::NotFound)?;
            let translation = Some(translation);
            Ok::<_, ClientError>(t.put(&key, &Message { translation, ..now })?)
        })?;
        if shows {
            self.emit(Event::Messages(chat));
        } else if asked {
            return Err(ClientError::NoLanguage);
        }
        Ok(())
    }

    /// `None`: nobody waits for it any more. What is too much work and was not asked for comes back as it is.
    fn render(
        &self,
        parts: &[Piece],
        from: &str,
        own: &str,
        asked: bool,
        still: impl Fn() -> bool,
    ) -> Result<Option<Styled>> {
        let ways = [(from, MIDDLE), (MIDDLE, own)].into_iter().filter(|(from, to)| from != to);
        let ways: Vec<String> = ways.map(|(from, to)| way(from, to)).collect();
        let mut engines = lock(&self.translator.engines);
        for way in &ways {
            if !engines.iter().any(|engine| engine.0 == *way) {
                if engines.len() >= WAYS
                    && let Some(old) = engines.iter().position(|(old, _)| !ways.contains(old))
                {
                    engines.remove(old);
                }
                let engine = self.engine(way)?;
                engines.push((way.clone(), engine));
            }
        }
        let (mut out, mut work) = (Vec::new(), vec![0; ways.len()]);
        for part in parts {
            if !part.words {
                out.extend(&part.letters);
                continue;
            }
            let plain = part.plain();
            let mut line = plain.trim().to_owned();
            for (way, work) in ways.iter().zip(&mut work) {
                if !still() {
                    return Ok(None);
                }
                let engine = engines.iter().find(|engine| engine.0 == *way);
                *work += engine.map_or(0, |(_, engine)| engine.cost(&line));
                if !asked && *work > WORK {
                    return Ok(Some(parts.iter().flat_map(|part| part.letters.clone()).collect()));
                }
                let Some(next) = engine.and_then(|(_, engine)| engine.translate(&line)) else {
                    engines.clear();
                    return Err(ClientError::Internal);
                };
                line = next;
            }
            let blanks = |c: &(char, Style)| c.0.is_whitespace();
            let (style, letters) = (part.style(), &part.letters);
            out.extend(letters.iter().take_while(|c| blanks(c)));
            out.extend(line.chars().map(|c| (if c == '\n' { ' ' } else { c }, style)));
            let after = letters.iter().rev().take_while(|c| blanks(c)).count();
            out.extend(letters.iter().skip(letters.len() - after));
        }
        Ok(Some(out.into_iter().collect()))
    }

    /// Reads and compares every file each time: nothing but what was listed ever gets to the parsers of the engine.
    fn engine(&self, way: &str) -> Result<Engine> {
        let key = m::tongue(way.as_bytes());
        let tongue: Tongue = self.db.get(&key)?.ok_or(ClientError::NoLanguage)?;
        if !tongue.ready() {
            return Err(ClientError::NoLanguage);
        }
        let mut all = Vec::new();
        for part in &tongue.files {
            let file = self.read_part(part.blob, 0, part.file.size, |_| true)?;
            let mut hash = Sha256::default();
            hash.update(&file);
            if hash.finish() != part.file.hash {
                // It comes once more.
                self.db.write(|t| again(t, &key, part.blob))?;
                self.retongue();
                return Err(ClientError::NoLanguage);
            }
            all.push((part.file.kind, file));
        }
        Engine::open(&all).ok_or(ClientError::Internal)
    }
}

impl Tongue {
    fn ready(&self) -> bool {
        self.files.iter().all(|part| part.whole)
    }
}

/// Asks for the files of a way. What is here already stays, and the rest comes as it was said last.
fn want(t: &mut Tx<'_>, all: &Catalogue, way: &str, direct: bool) -> Result<()> {
    let key = m::tongue(way.as_bytes());
    if let Some(tongue) = t.get::<Tongue>(&key)? {
        return Ok(t.put(&key, &Tongue { direct, ..tongue })?);
    }
    let mut files = Vec::new();
    for file in all.files(way) {
        let blob = t.next(m::COUNTER)?;
        files::create(t, blob, Blob::default(), false)?;
        files.push(Part { file: file.clone(), blob, whole: false });
    }
    if files.is_empty() {
        return Err(ClientError::BadInput);
    }
    Ok(t.put(&key, &Tongue { files, direct })?)
}

fn drop_way(t: &mut Tx<'_>, way: &str) -> Result<()> {
    let key = m::tongue(way.as_bytes());
    for part in t.get::<Tongue>(&key)?.into_iter().flat_map(|tongue| tongue.files) {
        files::drop_blob(t, part.blob)?;
    }
    Ok(t.del(&key)?)
}

/// What the files brought was something else.
fn again(t: &mut Tx<'_>, key: &[u8], blob: u64) -> Result<()> {
    let mut tongue: Tongue = t.get(key)?.ok_or(ClientError::NotFound)?;
    tongue.files.iter_mut().filter(|part| part.blob == blob).for_each(|part| part.whole = false);
    files::cut(t, blob, 0)?;
    Ok(t.put(key, &tongue)?)
}

/// A copy has no place for hundreds of megabytes that can be had again, and nobody was asked about downloading on the other device.
pub(crate) fn strip(t: &mut Tx<'_>) -> Result<()> {
    for key in t.keys(&m::tongues())? {
        let way = String::from_utf8_lossy(key.get(1..).unwrap_or_default()).into_owned();
        drop_way(t, &way)?;
    }
    let mut s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
    s.tongue = None;
    Ok(t.put(m::SETTINGS, &s)?)
}

/// A piece of a letter that goes through the engine, or one that stays as it is.
struct Piece {
    words: bool,
    letters: Vec<(char, Style)>,
}

impl Piece {
    fn plain(&self) -> String {
        self.letters.iter().map(|(c, _)| c).collect()
    }

    /// shortcut: bold on one word of a sentence is lost, for nobody knows where that word has gone. The engine can tell it
    /// (`translate_aligned`), take that when somebody misses it.
    fn style(&self) -> Style {
        let seen = self.letters.iter().filter(|(c, _)| !c.is_whitespace());
        seen.map(|(_, style)| *style).reduce(|all, style| all & style).unwrap_or_default()
    }
}

/// Links, emoji and the ends of lines stay. What is hidden is always a piece of its own, and stays hidden.
fn parts(text: &Styled) -> Vec<Piece> {
    let links = links(&text.plain());
    let joins =
        |c: char| matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{20e3}' | '\u{e0020}'..='\u{e007f}');
    let (mut all, mut at) = (Vec::<Piece>::new(), 0);
    for (c, style) in text.letters() {
        let words = c != '\n'
            && !joins(c)
            && !msgr_pack::is_emoji(c.encode_utf8(&mut [0; 4]))
            && !links.iter().any(|link| (link.start..link.end).contains(&at));
        at += c.len_utf8();
        let same = |piece: &&mut Piece| {
            let last = piece.letters.last().map_or(0, |(_, style)| *style);
            piece.words == words && (last ^ style) & HIDDEN == 0
        };
        match all.last_mut().filter(same) {
            Some(piece) => piece.letters.push((c, style)),
            None => all.push(Piece { words, letters: vec![(c, style)] }),
        }
    }
    // A full stop or a number between two links is nothing to translate.
    for piece in &mut all {
        piece.words &= piece.letters.iter().any(|(c, _)| c.is_alphabetic());
    }
    all
}

pub(crate) async fn run(client: &Arc<Client>) {
    tokio::join!(download(client), work(client));
}

/// Translates what is on the screen, one letter after another.
async fn work(client: &Arc<Client>) {
    /// The session is over: the thread of the engine ends with its sentence.
    struct Over<'a>(&'a Translator);
    impl Drop for Over<'_> {
        fn drop(&mut self) {
            self.0.rest();
        }
    }
    let translator = &client.translator;
    let _over = Over(translator);
    loop {
        let empty = translator.engines.try_lock().is_ok_and(|engines| engines.is_empty());
        let seen = translator.seen.notified();
        if empty {
            seen.await;
        } else if tokio::time::timeout(IDLE, seen).await.is_err() {
            translator.engines.try_lock().iter_mut().for_each(|engines| engines.clear());
            continue;
        }
        while let Some((chat, seq)) = translator.next() {
            let client = client.clone();
            // A letter that cannot be translated stays as it is.
            let _ = tokio::task::spawn_blocking(move || client.turn(chat, seq, false)).await;
        }
    }
}

async fn download(client: &Arc<Client>) {
    let mut state = client.net.state();
    let mut pause = PAUSES.0;
    // The way that has just failed: a file that comes the other way need not wait for it.
    let mut failed = None;
    let translator = &client.translator;
    let _ = renew(client);
    loop {
        let all = client.db.scan::<Tongue>(&m::tongues()).unwrap_or_default();
        let mut all: Vec<_> = all.into_iter().filter(|(_, tongue)| !tongue.ready()).collect();
        all.sort_by_key(|(_, tongue)| Some(tongue.direct) == failed);
        let now = *state.borrow_and_update();
        let next = all.into_iter().find_map(|(key, tongue)| {
            let open = match now {
                State::Ready => true,
                State::Off | State::Offline => false,
                State::Starting(_) | State::Blocked => tongue.direct,
            };
            let part = tongue.files.into_iter().find(|part| open && !part.whole)?;
            Some((key, part, tongue.direct))
        });
        let Some((key, part, direct)) = next else {
            tokio::select! {
                () = translator.asked.notified() => {}
                changed = state.changed() => if changed.is_err() { return },
            }
            continue;
        };
        let done = tokio::select! {
            done = take(client, &key, &part, direct) => done,
            // It may have to come another way now, and goes on from where it is.
            () = translator.asked.notified() => continue,
        };
        let Err(e) = done else {
            (*lock(&translator.trouble), pause, failed) = (None, PAUSES.0, None);
            client.emit(Event::Languages);
            continue;
        };
        failed = Some(direct);
        if e != ClientError::NoNetwork {
            *lock(&translator.trouble) = Some(e);
            client.emit(Event::Languages);
        }
        tokio::select! {
            () = tokio::time::sleep(pause) => pause = (2 * pause).min(PAUSES.1),
            () = translator.asked.notified() => pause = PAUSES.0,
        }
    }
}

/// The list of a newer program names other files: what has not come whole yet begins anew, for the old ones may be gone.
fn renew(client: &Client) -> Result<()> {
    let all = client.catalogue();
    client.db.write(|t| {
        for (key, tongue) in t.scan::<Tongue>(&m::tongues())? {
            let way = String::from_utf8_lossy(key.get(1..).unwrap_or_default()).into_owned();
            let now = all.files(&way);
            let same = tongue.files.iter().map(|part| &part.file).eq(now.iter().copied());
            if !tongue.ready() && !same {
                drop_way(t, &way)?;
                if !now.is_empty() {
                    want(t, &all, &way, tongue.direct)?;
                }
            }
        }
        Ok(())
    })
}

/// The rest of one file.
async fn take(client: &Client, key: &[u8], part: &Part, direct: bool) -> Result<()> {
    let (blob, size) = (part.blob, part.file.size);
    let begun = client.db.get::<Blob>(&m::blob(blob))?.ok_or(ClientError::NotFound)?;
    let mut at = begun.size;
    if at < size {
        let path = format!("{PLACE}{}", part.file.path);
        let mut rest = web::rest(&client.net, (SITE, direct), &path, at, size).await;
        for _ in 1..EXITS {
            if rest.is_ok() || direct {
                break;
            }
            rest = web::rest(&client.net, (SITE, direct), &path, at, size).await;
        }
        let mut rest = rest.map_err(|_| ClientError::NoNetwork)?;
        while at < size {
            let most = PORTION.min((size - at) as usize);
            let mut some = Vec::with_capacity(most);
            let mut near = (&mut rest).take(most as u64);
            let mut broken = false;
            while some.len() < most && !broken {
                let read = tokio::time::timeout(STALL, near.read_buf(&mut some)).await;
                broken = !matches!(read, Ok(Ok(1..)));
            }
            // What has come before the break need not come again.
            if !some.is_empty() {
                client.db.write(|t| files::write(t, blob, at as usize, &some))?;
                at += some.len() as u32;
                client.emit(Event::Languages);
            }
            if broken {
                return Err(ClientError::NoNetwork);
            }
        }
    }
    let mut hash = Sha256::default();
    let mut at = 0;
    while at < size {
        let some = client.read_part(blob, at, PORTION as u32, |_| true)?;
        hash.update(&some);
        at += some.len() as u32;
        tokio::task::yield_now().await;
    }
    let same = hash.finish() == part.file.hash;
    client.db.write(|t| {
        if !same {
            return again(t, key, blob);
        }
        let mut tongue: Tongue = t.get(key)?.ok_or(ClientError::NotFound)?;
        tongue.files.iter_mut().filter(|p| p.blob == blob).for_each(|p| p.whole = true);
        Ok(t.put(key, &tongue)?)
    })?;
    same.then_some(()).ok_or(ClientError::BadLanguage)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::styled::{BOLD, Run};
    use crate::testkit::{Dir, carry, friends, people, read, setup};

    async fn until<T>(what: &str, ready: impl Fn() -> Option<T>) -> T {
        let begun = Instant::now();
        loop {
            if let Some(got) = ready() {
                return got;
            }
            assert!(begun.elapsed() < Duration::from_secs(20), "{what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn here(c: &Client) -> Option<Vec<Had>> {
        c.tongues().unwrap().1.into_iter().map(|had| had.ready.then_some(had)).collect()
    }

    /// Two who know each other. The first one speaks Russian and has Czech and German.
    async fn learned(name: &str) -> (Dir, Arc<Client>, Arc<Client>, tokio::task::JoinHandle<()>) {
        let (dir, a, b) = friends(name);
        a.set_tongue(Some("ru"), false).unwrap();
        a.add_tongue("cs", false).unwrap();
        a.add_tongue("de", false).unwrap();
        let running = a.clone();
        let run = tokio::spawn(async move { running.run().await });
        until("the languages", || here(&a)).await;
        (dir, a, b, run)
    }

    fn last(c: &Client) -> Message {
        c.messages(1, 1).unwrap().pop().unwrap()
    }

    fn shown(c: &Client) -> Option<String> {
        last(c).translated().map(Styled::plain)
    }

    #[tokio::test]
    async fn languages_come_part_by_part_and_go() {
        let (dir, mut all) = people("tongues", 1);
        let a = all.pop().unwrap();
        let offers = a.languages();
        let offer = |code: &str| offers.iter().find(|offer| offer.code == code).unwrap().clone();
        assert_eq!((offer("en").read, offer("en").own), (Some(0), Some(0)));
        assert_eq!(offer("cs").name, "Čeština");
        assert!(offer("cs").read > Some(500_000) && offers.len() == 4);
        assert_eq!(a.tongues().unwrap(), (None, vec![]));
        assert_eq!(a.add_tongue("xx", false).err(), Some(ClientError::BadInput));
        assert_eq!(a.set_tongue(Some("xx"), false).err(), Some(ClientError::BadInput));

        // The site breaks off halfway each time, and what has come stays.
        std::fs::write(dir.0.join("net/broken"), "").unwrap();
        a.set_tongue(Some("ru"), false).unwrap();
        let running = a.clone();
        let run = tokio::spawn(async move { running.run().await });
        let half = until("a half", || a.tongues().unwrap().1.pop().filter(|had| had.got > 0)).await;
        assert!(half.own && !half.ready && half.got < half.size && half.size == 600_000);
        assert_eq!(a.tongue_trouble(), None, "no network is no trouble");
        std::fs::remove_file(dir.0.join("net/broken")).unwrap();
        a.add_tongue("cs", false).unwrap();
        let had = until("both", || here(&a)).await;
        let known = |had: &Had| (had.code.clone(), had.own, had.got == had.size);
        let known: Vec<_> = had.iter().map(known).collect();
        assert_eq!(known, [("ru".into(), true, true), ("cs".into(), false, true)]);

        // Nobody gets to the site through Tor. What had been asked for so comes directly as soon as the person wants it.
        std::fs::write(dir.0.join("net/walled"), "").unwrap();
        a.add_tongue("de", false).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let german = || a.tongues().unwrap().1.into_iter().find(|had| had.code == "de").unwrap();
        assert!(german().got == 0 && !german().direct);
        a.add_tongue("de", true).unwrap();
        until("past Tor", || german().ready.then_some(())).await;
        assert!(german().direct);
        std::fs::remove_file(dir.0.join("net/walled")).unwrap();
        a.remove_tongue("de").unwrap();

        // Something else came in place of the file: it is never used.
        std::fs::write(dir.0.join("net/spoiled"), "").unwrap();
        a.add_tongue("de", false).unwrap();
        until("the trouble", || a.tongue_trouble().filter(|e| *e == ClientError::BadLanguage))
            .await;
        assert!(german().got == 0 && !german().ready);
        std::fs::remove_file(dir.0.join("net/spoiled")).unwrap();
        a.add_tongue("de", false).unwrap();
        until("German", || here(&a)).await;
        assert_eq!(a.tongue_trouble(), None);

        // A copy has none of it, and what is removed leaves nothing behind.
        let copy = dir.0.join("copy");
        a.export_backup(&copy).unwrap();
        assert!(std::fs::metadata(&copy).unwrap().len() < 300_000);
        a.set_tongue(Some("en"), false).unwrap();
        a.remove_tongue("cs").unwrap();
        a.remove_tongue("de").unwrap();
        assert_eq!(a.tongues().unwrap(), (Some("en".into()), vec![]));
        a.set_tongue(None, false).unwrap();
        for left in [m::tongues(), m::blobs(), vec![b'a']] {
            assert!(a.db.write(|t| t.keys(&left)).unwrap().is_empty());
        }
        run.abort();
    }

    #[tokio::test]
    async fn letters_are_translated_as_they_come_on_the_screen() {
        let (_dir, a, b, run) = learned("turned").await;
        let say = |text: &Styled| {
            b.send_text(1, text.clone()).unwrap();
            carry(&b, &a);
        };
        say(&"Ahoj, jak se máš?".into());
        // Nothing was asked for yet.
        read(&a, 1, u64::MAX);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(last(&a).translation, None);

        // By hand.
        let (seq, oldest) = (last(&a).seq, a.messages(1, 1).unwrap()[0].seq);
        a.translate(1, seq).unwrap();
        assert_eq!(shown(&a).unwrap(), "Привет, как дела?");
        a.show_original(1, seq, true).unwrap();
        assert!(shown(&a).is_none() && last(&a).translation.is_some());
        a.translate(1, seq).unwrap();
        assert_eq!(shown(&a).unwrap(), "Привет, как дела?");
        assert_eq!(a.show_original(1, seq + 9, true).err(), Some(ClientError::NotFound));

        // The chat has a language: what was there before is translated too, and then whatever is shown.
        say(&"Uvidíme se večer".into());
        a.set_chat_tongue(1, Some("cs")).unwrap();
        assert_eq!(a.chat_tongue(1).unwrap().as_deref(), Some("cs"));
        assert_eq!(until("the last one", || shown(&a)).await, "Увидимся вечером");
        let words = "Tady je mapa: https://a.org/x 👍🏽\nHeslo je tajemství";
        let hidden = words.find("tajemství").unwrap();
        let bold = Run { start: 0, end: 13, style: BOLD };
        say(&Styled::new(words, &[bold, Run { start: hidden, end: words.len(), style: HIDDEN }]));
        read(&a, 1, u64::MAX);
        until("the map", || shown(&a)).await;
        let msg = last(&a);
        let made = msg.translated().unwrap();
        assert_eq!(made.plain(), "Вот карта: https://a.org/x 👍🏽\nПароль — секрет");
        assert!(made.veiled().ends_with("Пароль — ▒▒▒▒▒▒"));
        assert_eq!(made.runs()[0].style, BOLD);
        // English needs nothing more, and is told from Czech even where Czech is usual.
        let codes = |all: Vec<Language>| all.into_iter().map(|l| l.code).collect::<Vec<_>>();
        assert_eq!(codes(a.readable().unwrap()), ["de", "cs", "en"]);
        let links = msg.links();
        assert_eq!((links.len(), &*links[0].address), (1, "https://a.org/x"));

        // What was further up when the chat got its language stays as it is, though it comes on the screen.
        let original = |msg: &mut Message| msg.translation = None;
        a.db.write::<_, DbError>(|t| {
            let (key, corner) = (m::message(1, oldest), m::corner(1));
            let mut msg: Message = t.get(&key)?.unwrap();
            original(&mut msg);
            t.put(&key, &msg)?;
            let now: Corner = t.get(&corner)?.unwrap();
            t.put(&corner, &Corner { tongue: Some(("cs".into(), oldest + 1)), ..now })
        })
        .unwrap();
        a.wish(1, [oldest].into_iter());
        assert!(lock(&a.translator.queue).1.is_empty());

        // Ours, in our language, of another alphabet, and without words: nothing happens, and it is not tried again.
        for text in ["Привет, что нового?", "שלום", "👍 12:30"] {
            say(&text.into());
            read(&a, 1, u64::MAX);
            let done = until("looked at", || last(&a).translation).await;
            assert_eq!(done.text, None, "{text}");
            let seq = last(&a).seq;
            assert_eq!(a.translate(1, seq).err(), Some(ClientError::NoLanguage), "{text}");
        }
        a.send_text(1, "Ahoj, jak se máš?").unwrap();
        read(&a, 1, u64::MAX);
        a.set_chat_tongue(1, Some("en")).unwrap();
        say(&"See you tonight".into());
        read(&a, 1, u64::MAX);
        assert_eq!(until("English", || shown(&a)).await, "Увидимся вечером");
        a.set_chat_tongue(1, Some("cs")).unwrap();
        // A very long letter waits for the person.
        say(&"Uvidíme se večer. ".repeat(300).into());
        read(&a, 1, u64::MAX);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let left = a.messages(1, 3).unwrap().into_iter().filter(|m| m.translation.is_none());
        assert_eq!(left.map(|m| m.outgoing).collect::<Vec<_>>(), [true, false]);
        a.translate(1, last(&a).seq).unwrap();
        assert!(shown(&a).is_some());

        // So does a shorter one that would take as long.
        say(&"a ".repeat(WORK + 1).into());
        read(&a, 1, u64::MAX);
        let done = until("given up", || last(&a).translation).await;
        assert_eq!(done.text, None);
        a.translate(1, last(&a).seq).unwrap();
        assert!(shown(&a).is_some());

        // Without the language the chat goes on as before.
        a.remove_tongue("cs").unwrap();
        assert_eq!(a.chat_tongue(1).unwrap(), None);
        // Of a letter that is gone nothing stays.
        let seq = last(&a).seq;
        a.remove_message(1, seq).unwrap();
        assert_eq!(a.translate(1, seq).err(), Some(ClientError::NotFound));
        run.abort();
    }

    #[tokio::test]
    async fn a_hidden_chat_is_left_alone() {
        let (_dir, a, b, run) = learned("veil").await;
        b.send_text(1, "Ahoj, jak se máš?").unwrap();
        carry(&b, &a);
        let seq = last(&a).seq;
        a.hide(1, "длинный пароль").unwrap();
        assert_eq!(a.translate(1, seq).err(), Some(ClientError::NotFound));
        assert_eq!(a.set_chat_tongue(1, Some("cs")).err(), Some(ClientError::NotFound));
        assert!(a.reveal("длинный пароль").unwrap());
        a.set_chat_tongue(1, Some("cs")).unwrap();
        until("revealed", || shown(&a)).await;
        // The engines leave the memory with the last one who needed them, and come again.
        assert_eq!(lock(&a.translator.engines).len(), 2);
        run.abort();
        let _ = run.await;
        assert_eq!(a.translator.next(), None);
    }

    /// A file that was changed on the disk or by a newer list never comes to the engine.
    #[tokio::test]
    async fn a_file_is_compared_each_time_it_is_read() {
        let (_dir, a, _) = setup("compared");
        a.set_tongue(Some("ru"), false).unwrap();
        let key = m::tongue(b"en ru");
        let change = |f: &dyn Fn(&mut Part)| {
            let mut tongue: Tongue = a.db.get(&key).unwrap().unwrap();
            tongue.files.iter_mut().for_each(f);
            a.db.write::<_, DbError>(|t| t.put(&key, &tongue)).unwrap();
        };
        assert_eq!(a.engine("en ru").err(), Some(ClientError::NoLanguage));
        let blob = a.db.get::<Tongue>(&key).unwrap().unwrap().files[0].blob;
        a.db.write(|t| files::write(t, blob, 0, &[7; 600_000])).unwrap();
        change(&|part| part.whole = true);
        assert_eq!(a.engine("en ru").err(), Some(ClientError::NoLanguage));
        assert!(!here(&a).is_some_and(|had| had[0].ready) && a.file_size(blob).unwrap() == 0);
        // The list names another file now: the unfinished one begins anew.
        change(&|part| part.file.size = 5);
        renew(&a).unwrap();
        let new = a.db.get::<Tongue>(&key).unwrap().unwrap();
        assert!(new.files[0].blob != blob && new.files[0].file.size == 600_000);
        assert!(!a.db.has(&m::blob(blob)).unwrap());
    }
}
