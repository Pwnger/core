//! Translation of letters on the device. The person has a general package, which tells languages apart and translates
//! into their own, and downloads the languages of others; the files come through Tor, or directly if the person wants it so, and
//! lie in the database. What was made of a letter lies in the letter itself.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use msgr_net::crypto::Sha256;
use msgr_net::net::State;
use msgr_net::web;
use msgr_translate::{Broken, Catalogue, Detector, Engine, Kind, near, ours, way};
pub use msgr_translate::{Language, MIDDLE};
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::client::{Client, ClientError, Event, Result};
use crate::db::{DbError, Tx};
use crate::echoes;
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
/// So many of the last letters are translated at once when that is switched on in a chat.
const RECENT: usize = 20;
/// The language of a chat is the one most of so many last letters of the others are in.
const HEARD: usize = 5;

/// So many engines at most: the way from the language of somebody else and the one into that of the person.
const WAYS: usize = 2;

/// What is on the screen. In the console letters of several chats stand there together.
#[derive(Default)]
struct Queue {
    shown: Vec<(u32, Vec<u64>)>,
    /// The same when nobody looks for the moment.
    left: Vec<(u32, Vec<u64>)>,
    /// The last ones of a chat at the moment its translation was switched on: they are all wanted, on the screen or not.
    first: HashMap<u32, Vec<u64>>,
    /// The next one last.
    letters: Vec<(u32, u64)>,
    /// Those that need nothing, or a language that is not here. Every look at the chat names them again, and telling a
    /// language costs the battery.
    idle: HashSet<(u32, u64)>,
    /// The usual language of a chat, as far as it was asked for.
    usual: HashMap<u32, Option<String>>,
    /// Grows when other languages are here: what has been found before that may be wrong now.
    turns: u32,
}

impl Queue {
    fn anew(&mut self) {
        self.idle.clear();
        self.turns += 1;
    }

    /// Short letters are told by the usual language of their chat: when it turns out to be another one, they are looked at again.
    fn usual(&mut self, chat: u32, usual: Option<&str>) {
        let now = usual.map(str::to_owned);
        if self.usual.insert(chat, now.clone()).is_some_and(|before| before != now) {
            self.idle.retain(|(of, _)| *of != chat);
            self.look(chat);
        }
    }

    /// What is on the screen has to be looked at, if it is not known to need nothing.
    fn look(&mut self, chat: u32) {
        self.letters.retain(|(of, _)| *of != chat);
        let shown = self.shown.iter().filter(|(of, _)| *of == chat);
        let first = self.first.get(&chat).into_iter().flatten();
        let all: BTreeSet<u64> =
            shown.flat_map(|(_, all)| all.iter().chain(first.clone())).copied().collect();
        let all = all.into_iter().map(|seq| (chat, seq));
        self.letters.extend(all.filter(|one| !self.idle.contains(one)));
    }

    /// The person is in this chat, and the letter is on the screen or one of the first.
    fn sees(&self, chat: u32, seq: u64) -> bool {
        let first = || self.first.get(&chat).is_some_and(|first| first.contains(&seq));
        self.shown.iter().any(|(of, all)| *of == chat && (all.contains(&seq) || first()))
    }
}

#[derive(Default)]
struct Engines {
    all: Vec<(String, Engine)>,
    used: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Translator {
    /// There is something to download.
    asked: Notify,
    /// A letter of a chat with translation is on the screen.
    seen: Notify,
    queue: Mutex<Queue>,
    engines: Mutex<Engines>,
    detector: Mutex<Option<Arc<Detector>>>,
    trouble: Mutex<Option<ClientError>>,
    /// Languages of the person as the system calls them, the best known first.
    speaks: Mutex<Vec<String>>,
    /// The session is over.
    over: AtomicBool,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Translator {
    /// Nobody looks at letters now.
    pub(crate) fn rest(&self) {
        let mut queue = lock(&self.queue);
        queue.letters.clear();
        if !queue.shown.is_empty() {
            queue.left = std::mem::take(&mut queue.shown);
        }
    }

    fn next(&self) -> Option<(u32, u64)> {
        lock(&self.queue).letters.pop()
    }

    fn sees(&self, chat: u32, seq: u64) -> bool {
        lock(&self.queue).sees(chat, seq)
    }
}

/// A language that can be had, and how many bytes it takes: to read it, and to have letters turned into it. The second is
/// the general package, and with English it is only the detector.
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
    /// The general package: letters are turned into this language.
    pub own: bool,
    pub size: u32,
    pub got: u32,
    pub ready: bool,
    /// Its files come past Tor.
    pub direct: bool,
}

/// A chat where letters are translated as they come on the screen.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Heard {
    /// The language most of the last letters are in, if it is not one's own and can be told.
    pub language: Option<String>,
    /// What has to be downloaded for it, as in `Client::translate`.
    pub missing: Option<String>,
}

enum Need {
    Nothing,
    /// It is on its way.
    Time,
    Files(String),
}

/// What is missing to translate from this language.
fn need(had: &[Had], from: Option<&str>) -> Need {
    let general = (MIDDLE, had.iter().find(|had| had.own));
    let other = from.filter(|from| *from != MIDDLE);
    let other = other.map(|from| (from, had.iter().find(|had| !had.own && had.code == from)));
    let all = || std::iter::once(general).chain(other);
    if let Some((code, _)) = all().find(|(_, had)| had.is_none()) {
        return Need::Files(code.into());
    }
    let ready = all().filter_map(|(_, had)| had).all(|had| had.ready);
    if ready { Need::Nothing } else { Need::Time }
}

impl Client {
    fn catalogue(&self) -> Catalogue {
        self.net.languages().map_or_else(Catalogue::default, |list| Catalogue::read(&list))
    }

    /// Languages of the person as the system names them, the best known first: into the first one letters are translated, if
    /// there is a way into it and the person has chosen nothing else.
    pub fn speaks(&self, tags: Vec<String>) {
        *lock(&self.translator.speaks) = tags;
    }

    /// All languages there are.
    pub fn languages(&self) -> Vec<Offer> {
        let all = self.catalogue();
        let offer = |Language { code, name }: &Language| Offer {
            read: if code == MIDDLE { Some(0) } else { all.size(code, MIDDLE) },
            own: all.size(MIDDLE, code),
            code: code.clone(),
            name: name.clone(),
        };
        all.languages.iter().map(offer).collect()
    }

    /// Languages to translate into that the person most likely understands, for whom there is no way into their own.
    pub fn near_tongues(&self) -> Vec<String> {
        let (all, tags) = (self.catalogue(), lock(&self.translator.speaks).clone());
        let known = tags.iter().filter_map(|tag| ours(&all.languages, tag));
        let mut near: Vec<&str> =
            known.chain(tags.iter().take(1).flat_map(|tag| near(tag))).collect();
        near.retain(|code| all.size(MIDDLE, code).is_some());
        let mut out = Vec::<String>::new();
        for code in near {
            if !out.iter().any(|known| known == code) {
                out.push(code.into());
            }
        }
        out
    }

    /// The language letters are turned into (`None`: the person has to choose one), and the files that are here.
    pub fn tongues(&self) -> Result<(Option<String>, Vec<Had>)> {
        let all = self.catalogue();
        let system = || {
            let tags = lock(&self.translator.speaks);
            let own = ours(&all.languages, tags.first()?)?;
            all.size(MIDDLE, own).map(|_| own.to_owned())
        };
        let own = self.settings()?.tongue.or_else(system);
        let had = self.db.scan::<Tongue>(&m::tongues())?.into_iter().map(|(_, tongue)| {
            let (from, to) = &tongue.way;
            let code = if from == MIDDLE { to } else { from };
            let name = all.languages.iter().find(|l| l.code == *code).map_or(code, |l| &l.name);
            let got = |part: &Part| {
                let here = self.db.get::<Blob>(&m::blob(part.blob)).ok()??;
                Some(here.size)
            };
            Had {
                own: from == MIDDLE,
                size: tongue.files.iter().map(|part| part.file.size).sum(),
                got: tongue.files.iter().filter_map(got).sum(),
                ready: tongue.ready(),
                direct: tongue.direct,
                code: code.to_owned(),
                name: name.to_owned(),
            }
        });
        let mut had: Vec<Had> = had.collect();
        had.sort_by_key(|had| (!had.own, had.name.to_lowercase()));
        Ok((own, had))
    }

    /// Why the files are not coming, if it is not for want of a network.
    pub fn tongue_trouble(&self) -> Option<ClientError> {
        *lock(&self.translator.trouble)
    }

    /// The language letters are turned into. The general package of the former one goes, and that of the new one is asked for
    /// at once, through Tor or directly, if `direct` says how.
    pub fn set_tongue(&self, code: &str, direct: Option<bool>) -> Result<()> {
        let all = self.catalogue();
        all.size(MIDDLE, code).ok_or(ClientError::BadInput)?;
        self.db.write(|t| {
            for (key, tongue) in t.scan::<Tongue>(&m::tongues())? {
                if tongue.way.0 == MIDDLE && tongue.way.1 != code {
                    drop_way(t, &key, &tongue)?;
                }
            }
            own(t, code)?;
            direct.map_or(Ok(()), |direct| want(t, &all, (MIDDLE, code), direct))
        })?;
        self.retongue();
        Ok(())
    }

    /// Asks for a language of others, or with English for the general package, through Tor or `direct`. The general package
    /// comes with the first language if it is not here yet.
    pub fn take_tongue(&self, code: &str, direct: bool) -> Result<()> {
        let all = self.catalogue();
        let (system, _) = self.tongues()?;
        self.db.write(|t| {
            let chosen = t.get::<Settings>(m::SETTINGS)?.and_then(|s| s.tongue);
            let to = &chosen.or(system).ok_or(ClientError::NoLanguage)?;
            own(t, to)?;
            let here = t.scan::<Tongue>(&m::tongues())?;
            // What is written in the own language needs no translation, but it may be on its way from before.
            let known = |code: &str| here.iter().any(|(_, tongue)| tongue.way.0 == code);
            let other = Some(code).filter(|code| *code != MIDDLE && (*code != to || known(code)));
            if other.is_none() || !known(MIDDLE) {
                want(t, &all, (MIDDLE, to), direct)?;
            }
            other.map_or(Ok(()), |code| want(t, &all, (code, MIDDLE), direct))
        })?;
        self.retongue();
        Ok(())
    }

    /// Its files go; with English these are the files of the general package.
    pub fn remove_tongue(&self, code: &str) -> Result<()> {
        self.db.write(|t| {
            for (key, tongue) in t.scan::<Tongue>(&m::tongues())? {
                if tongue.way.0 == code {
                    drop_way(t, &key, &tongue)?;
                }
            }
            Ok::<_, ClientError>(())
        })?;
        self.retongue();
        Ok(())
    }

    fn retongue(&self) {
        let translator = &self.translator;
        (*lock(&translator.trouble), *lock(&translator.detector)) = (None, None);
        lock(&translator.queue).anew();
        translator.asked.notify_one();
        self.emit(Event::Languages);
    }

    /// `None`: letters of this chat are translated only by hand.
    pub fn chat_tongue(&self, chat: u32) -> Result<Option<Heard>> {
        self.shown(chat)?;
        let corner: Option<Corner> = self.db.get(&m::corner(chat))?;
        if corner.and_then(|corner| corner.tongue).is_none() {
            return Ok(None);
        }
        let (own, had) = self.tongues()?;
        let language = match own.zip(self.detector()?) {
            Some((own, detector)) => {
                let usual = self.usual(chat, &detector, &own, &had)?;
                lock(&self.translator.queue).usual(chat, usual.as_deref());
                self.translator.seen.notify_one();
                usual
            }
            None => None,
        };
        let missing = match need(&had, language.as_deref()) {
            Need::Files(code) => Some(code),
            Need::Time | Need::Nothing => None,
        };
        Ok(Some(Heard { language, missing }))
    }

    /// From now on letters are translated as they come on the screen. The last ones are translated at once, older ones only by
    /// hand: looking through a long chat would keep the processor busy for minutes.
    pub fn set_chat_tongue(&self, chat: u32, on: bool) -> Result<()> {
        let recent = self.messages(chat, RECENT)?;
        let first = recent.iter().map(|msg| msg.seq).min().unwrap_or_default();
        self.change_corner(chat, |corner| corner.tongue = on.then_some(first))?;
        let recent: Vec<u64> = recent.iter().map(|msg| msg.seq).collect();
        let mut queue = lock(&self.translator.queue);
        queue.anew();
        queue.first.remove(&chat);
        if on {
            queue.first.insert(chat, recent.clone());
        }
        drop(queue);
        self.wish(chat, recent.into_iter());
        Ok(())
    }

    /// The language most of the last letters of the others are in, those in our own left out.
    fn usual(&self, chat: u32, all: &Detector, own: &str, had: &[Had]) -> Result<Option<String>> {
        let here = at_hand(own, had);
        let mut texts = Vec::new();
        // Mostly the last ones are enough; further up than that nothing says much about today.
        for far in [RECENT, 10 * RECENT] {
            let letters = self.messages(chat, far)?;
            let whole = letters.len() < far;
            let heard = letters.iter().rev().filter(|msg| !msg.outgoing);
            let heard = heard.filter_map(|msg| match &msg.body {
                Body::Text(text) => Some(text.plain()),
                _ => None,
            });
            texts = heard.take(HEARD).collect::<Vec<String>>();
            if whole || texts.len() == HEARD {
                break;
            }
        }
        texts.retain(|text| all.guess(text, &here, None).as_deref() != Some(own));
        Ok(all.common(&texts, &here))
    }

    /// The person is back in this chat: the same letters are on the screen, and nobody reports them anew.
    pub(crate) fn wish_again(&self, chat: u32) {
        let left = std::mem::take(&mut lock(&self.translator.queue).left);
        for (_, letters) in left.into_iter().filter(|(of, _)| *of == chat) {
            self.wish(chat, letters.into_iter());
        }
    }

    /// These letters are before the eyes of the person now. `mark_read` says it too; a program that calls that only when there
    /// is something new to read says the rest here.
    pub fn on_screen(&self, chat: u32, letters: impl IntoIterator<Item = u64>) {
        let letters: Vec<u64> = letters.into_iter().collect();
        // If the disk is full, the next look says it again.
        let _ = echoes::seen(self, chat, &letters);
        self.wish(chat, letters.into_iter());
    }

    /// These letters are wanted in the language of the person, the newest are looked at first.
    pub(crate) fn wish(&self, chat: u32, letters: impl Iterator<Item = u64>) {
        let letters: Vec<u64> = letters.collect();
        let corner = self.db.get::<Corner>(&m::corner(chat)).ok().flatten();
        let first = corner.and_then(|corner| corner.tongue);
        let mut queue = lock(&self.translator.queue);
        queue.shown.retain(|(of, _)| *of != chat);
        if let Some(first) = first {
            let mut all: Vec<u64> = letters.into_iter().filter(|seq| *seq >= first).collect();
            all.sort_unstable();
            queue.shown.push((chat, all));
        }
        queue.look(chat);
        self.translator.seen.notify_one();
    }

    /// The person wants this letter in their own language. Takes as long as the engine needs. What comes back is the language
    /// that has to be downloaded first; English stands for the general package.
    pub fn translate(&self, chat: u32, seq: u64) -> Result<Option<String>> {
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

    fn turn(&self, chat: u32, seq: u64, asked: bool) -> Result<Option<String>> {
        self.shown(chat)?;
        let msg: Message = self.db.get(&m::message(chat, seq))?.ok_or(ClientError::NotFound)?;
        let Body::Text(text) = &msg.body else { return Ok(None) };
        if msg.outgoing || !asked && text.raw().len() > AUTO {
            return Ok(None);
        }
        let (own, had) = self.tongues()?;
        let before = msg.translation.as_ref().filter(|t| Some(&t.to) == own.as_ref());
        if before.is_some_and(|t| t.text.is_some()) {
            if asked {
                self.show_original(chat, seq, false)?;
            }
            return Ok(None);
        }
        let lacks = |from: Option<&str>| match need(&had, from) {
            Need::Nothing => Ok(None),
            Need::Time => Err(ClientError::Coming),
            Need::Files(code) => Ok(Some(code)),
        };
        let (Some(own), None) = (&own, lacks(None)?) else { return Ok(Some(MIDDLE.into())) };
        let detector = self.detector()?.ok_or(ClientError::Coming)?;
        let parts = parts(text);
        let words = parts.iter().filter(|part| part.words).map(Piece::plain);
        let words = words.collect::<Vec<_>>().join(" ");
        let usual = self.usual(chat, &detector, own, &had)?;
        lock(&self.translator.queue).usual(chat, usual.as_deref());
        let from = detector.guess(&words, &at_hand(own, &had), usual.as_deref());
        let from = from.filter(|from| from != own).ok_or(ClientError::NoLanguage)?;
        // It has been tried already, and nothing came of it.
        if !asked && before.is_some_and(|t| t.from == from) {
            return Err(ClientError::NoLanguage);
        }
        if let Some(code) = lacks(Some(&from))? {
            return Ok(Some(code));
        }
        let translator = &self.translator;
        let still =
            || !translator.over.load(Ordering::Relaxed) && (asked || translator.sees(chat, seq));
        let Some(made) = self.render(&parts, &from, own, asked, &still)? else { return Ok(None) };
        let made = Some(made).filter(|made| made.plain() != text.plain());
        let shows = made.is_some();
        // Into another language now, but they have asked to see it as it came.
        let original = !asked && msg.translation.as_ref().is_some_and(|t| t.original);
        let translation = Translation { from, to: own.clone(), text: made, original };
        self.shown(chat)?;
        self.db.write(|t| {
            // It may have been deleted or have disappeared.
            let key = m::message(chat, seq);
            let now: Message = t.get(&key)?.ok_or(ClientError::NotFound)?;
            // Translated by hand and by itself at once: the person may have looked at the first and gone back to the original.
            let other = now.translation.as_ref().filter(|_| now.translation != msg.translation);
            // And the language to translate into may be another one by now.
            let into = t.get::<Settings>(m::SETTINGS)?.and_then(|s| s.tongue);
            // Switched off while the engine was at work.
            let off = || {
                let corner = t.get::<Corner>(&m::corner(chat))?;
                Ok::<_, DbError>(!asked && corner.and_then(|c| c.tongue).is_none())
            };
            if off()?
                || other.is_some_and(|t| t.text.is_some())
                || into.is_some_and(|to| to != translation.to)
            {
                return Ok(());
            }
            let translation = Some(translation);
            Ok::<_, ClientError>(t.put(&key, &Message { translation, ..now })?)
        })?;
        if shows {
            self.emit(Event::Messages(chat));
        } else if asked {
            return Err(ClientError::NoLanguage);
        }
        Ok(None)
    }

    /// `None`: nobody waits for it any more. What is too much work and was not asked for comes back as it is.
    fn render(
        &self,
        parts: &[Piece],
        from: &str,
        own: &str,
        asked: bool,
        still: &dyn Fn() -> bool,
    ) -> Result<Option<Styled>> {
        let ways = [(from, MIDDLE), (MIDDLE, own)].into_iter().filter(|(from, to)| from != to);
        let names: Vec<String> = ways.clone().map(|(from, to)| way(from, to)).collect();
        let mut engines = lock(&self.translator.engines);
        for ((from, to), name) in ways.zip(&names) {
            if !engines.all.iter().any(|engine| engine.0 == *name) {
                if engines.all.len() >= WAYS
                    && let Some(old) = engines.all.iter().position(|(old, _)| !names.contains(old))
                {
                    engines.all.remove(old);
                }
                let engine = self.engine(from, to)?;
                engines.all.push((name.clone(), engine));
                engines.used = Some(Instant::now());
            }
        }
        let plain =
            |part: &Piece| if part.words { part.plain().trim().to_owned() } else { String::new() };
        let mut lines: Vec<String> = parts.iter().map(plain).collect();
        for name in &names {
            let (_, engine) =
                engines.all.iter().find(|engine| engine.0 == *name).ok_or(ClientError::Internal)?;
            let full = || lines.iter().filter(|line| !line.is_empty());
            // All of it is counted before anything is done.
            if !asked && full().map(|line| engine.cost(line)).fold(0, usize::saturating_add) > WORK
            {
                return Ok(Some(parts.iter().flat_map(|part| part.letters.clone()).collect()));
            }
            let mut next = Vec::new();
            for line in &lines {
                let made = if line.is_empty() {
                    Ok(Some(String::new()))
                } else {
                    engine.translate(line, still)
                };
                match made {
                    Ok(Some(made)) => next.push(made),
                    Ok(None) => return Ok(None),
                    Err(Broken) => {
                        engines.all.clear();
                        return Err(ClientError::Internal);
                    }
                }
            }
            lines = next;
        }
        engines.used = Some(Instant::now());
        drop(engines);
        let mut out = Vec::new();
        for (part, line) in parts.iter().zip(&lines) {
            if !part.words {
                out.extend(&part.letters);
                continue;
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

    fn engine(&self, from: &str, to: &str) -> Result<Engine> {
        let all = self.open_way(from, to, |kind| kind != Kind::Detector)?;
        Engine::open(&all).ok_or(ClientError::Internal)
    }

    /// `None`: the general package is not here yet. It takes a megabyte of memory and stays there.
    fn detector(&self) -> Result<Option<Arc<Detector>>> {
        let mut kept = lock(&self.translator.detector);
        if kept.is_none() {
            let (own, had) = self.tongues()?;
            let Some(own) = own.filter(|_| had.iter().any(|had| had.own && had.ready)) else {
                return Ok(None);
            };
            let all = self.open_way(MIDDLE, &own, |kind| kind == Kind::Detector)?;
            let codes =
                self.catalogue().languages.into_iter().map(|language| language.code).collect();
            let found = all.first().and_then(|(_, file)| Detector::open(file, codes));
            *kept = Some(Arc::new(found.ok_or(ClientError::Internal)?));
        }
        Ok(kept.clone())
    }

    /// Reads and compares every file each time: nothing but what was listed ever gets to the parsers.
    fn open_way(
        &self,
        from: &str,
        to: &str,
        of: impl Fn(Kind) -> bool,
    ) -> Result<Vec<(Kind, Vec<u8>)>> {
        let key = m::tongue(&self.db.name(way(from, to).as_bytes())?);
        let tongue: Tongue = self.db.get(&key)?.ok_or(ClientError::NoLanguage)?;
        if !tongue.ready() {
            return Err(ClientError::Coming);
        }
        let mut all = Vec::new();
        for part in tongue.files.iter().filter(|part| of(part.file.kind)) {
            let file = match self.read_part(part.blob, 0, part.file.size, |_| true) {
                Err(ClientError::Db(DbError::Damaged)) => None,
                file => Some(file?),
            };
            let same = |file: &Vec<u8>| {
                let mut hash = Sha256::default();
                hash.update(file);
                hash.finish() == part.file.hash
            };
            let Some(file) = file.filter(same) else {
                // It comes once more.
                self.db.write(|t| again(t, &key, part.blob))?;
                self.translator.asked.notify_one();
                self.emit(Event::Languages);
                return Err(ClientError::Coming);
            };
            all.push((part.file.kind, file));
        }
        Ok(all)
    }
}

/// What the person has or is getting, and with it their own language and English.
fn at_hand<'a>(own: &'a str, had: &'a [Had]) -> Vec<&'a str> {
    had.iter().map(|had| &*had.code).chain([own, MIDDLE]).collect()
}

impl Tongue {
    fn ready(&self) -> bool {
        self.files.iter().all(|part| part.whole)
    }
}

/// From the first download on the language stays the same, whatever the system speaks later.
fn own(t: &mut Tx<'_>, code: &str) -> Result<()> {
    let s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
    Ok(t.put(m::SETTINGS, &Settings { tongue: Some(code.into()), ..s })?)
}

/// Asks for the files of a way. What is here already stays, and the rest comes as it was said last.
fn want(t: &mut Tx<'_>, all: &Catalogue, (from, to): (&str, &str), direct: bool) -> Result<()> {
    // Which languages a person reads is nobody's business, and keys lie in the database as they are.
    let key = m::tongue(&t.name(way(from, to).as_bytes())?);
    if let Some(tongue) = t.get::<Tongue>(&key)? {
        return Ok(t.put(&key, &Tongue { direct, ..tongue })?);
    }
    let mut files = Vec::new();
    for file in all.files(from, to) {
        let blob = t.next(m::COUNTER)?;
        files::create(t, blob, Blob::default(), false)?;
        files.push(Part { file: file.clone(), blob, whole: false });
    }
    if files.is_empty() {
        return Err(ClientError::BadInput);
    }
    Ok(t.put(&key, &Tongue { way: (from.into(), to.into()), files, direct })?)
}

fn drop_way(t: &mut Tx<'_>, key: &[u8], tongue: &Tongue) -> Result<()> {
    for part in &tongue.files {
        files::drop_blob(t, part.blob)?;
    }
    Ok(t.del(key)?)
}

/// What the files brought was something else.
fn again(t: &mut Tx<'_>, key: &[u8], blob: u64) -> Result<()> {
    let mut tongue: Tongue = t.get(key)?.ok_or(ClientError::NotFound)?;
    tongue.files.iter_mut().filter(|part| part.blob == blob).for_each(|part| part.whole = false);
    files::cut(t, blob, 0)?;
    Ok(t.put(key, &tongue)?)
}

/// What the disk has lost comes once more.
pub(crate) fn mend(t: &mut Tx<'_>) -> Result<()> {
    for (key, tongue) in t.scan::<Tongue>(&m::tongues())? {
        for Part { blob, .. } in &tongue.files {
            if !t.has(&m::blob(*blob))? {
                files::create(t, *blob, Blob::default(), false)?;
                again(t, &key, *blob)?;
            }
        }
    }
    Ok(())
}

/// A copy has no place for hundreds of megabytes that can be had again, and nobody was asked about downloading on the other device.
pub(crate) fn strip(t: &mut Tx<'_>) -> Result<()> {
    for (key, tongue) in t.scan::<Tongue>(&m::tongues())? {
        drop_way(t, &key, &tongue)?;
    }
    let s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
    Ok(t.put(m::SETTINGS, &Settings { tongue: None, ..s })?)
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
            self.0.over.store(true, Ordering::Relaxed);
            self.0.rest();
        }
    }
    let translator = &client.translator;
    translator.over.store(false, Ordering::Relaxed);
    let _over = Over(translator);
    loop {
        // While a letter is being translated by hand the lock is taken.
        let used = translator.engines.try_lock().map_or(Some(Instant::now()), |mut engines| {
            if engines.used.is_some_and(|used| used.elapsed() >= IDLE) {
                *engines = Engines::default();
            }
            engines.used
        });
        if let Some((chat, seq)) = translator.next() {
            let client = client.clone();
            let turns = lock(&translator.queue).turns;
            // A letter that cannot be translated stays as it is, also one that the engine has stumbled over.
            let done = tokio::task::spawn_blocking(move || client.turn(chat, seq, false)).await;
            let mut queue = lock(&translator.queue);
            if matches!(
                done,
                Ok(Ok(Some(_)) | Err(ClientError::NoLanguage | ClientError::Internal))
            ) && queue.turns == turns
            {
                queue.idle.insert((chat, seq));
            }
            // Done with it, unless the person has left in the middle.
            if matches!(done, Ok(Ok(None))) && queue.sees(chat, seq) {
                queue.first.entry(chat).and_modify(|first| first.retain(|one| *one != seq));
            }
            continue;
        }
        let seen = translator.seen.notified();
        match used {
            None => seen.await,
            Some(used) => _ = tokio::time::timeout_at(used + IDLE, seen).await,
        }
    }
}

async fn download(client: &Arc<Client>) {
    let mut state = client.net.state();
    // Files that have failed: when each is asked for again, and how long it waits after the next failure.
    let mut later = HashMap::<u64, (Instant, Duration)>::new();
    let translator = &client.translator;
    let _ = renew(client);
    loop {
        let Ok(mut all) = client.db.scan::<Tongue>(&m::tongues()) else {
            tokio::time::sleep(PAUSES.0).await;
            continue;
        };
        // Without the general package the others are of no use.
        all.sort_by_key(|(_, tongue)| tongue.way.0 != MIDDLE);
        let now = *state.borrow_and_update();
        let open = |direct: bool| match now {
            State::Ready => true,
            State::Off | State::Offline => false,
            State::Starting(_) | State::Blocked => direct,
        };
        let all =
            all.into_iter().filter(|(_, tongue)| open(tongue.direct)).flat_map(|(key, tongue)| {
                let files = tongue.files.into_iter().filter(|part| !part.whole);
                files.map(move |part| (key.clone(), part, tongue.direct))
            });
        let time = |part: &Part| later.get(&part.blob).map(|(time, _)| *time);
        let Some((key, part, direct)) = all.min_by_key(|(_, part, _)| time(part)) else {
            tokio::select! {
                () = translator.asked.notified() => later.clear(),
                changed = state.changed() => if changed.is_err() { return },
            }
            continue;
        };
        if let Some(time) = time(&part).filter(|time| *time > Instant::now()) {
            tokio::select! {
                () = translator.asked.notified() => later.clear(),
                () = tokio::time::sleep_until(time) => {}
                changed = state.changed() => match changed {
                    Ok(()) if *state.borrow() == State::Ready => later.clear(),
                    Ok(()) => {}
                    Err(_) => return,
                },
            }
            continue;
        }
        let done = tokio::select! {
            biased;
            // It may have to come another way now, and goes on from where it is.
            () = translator.asked.notified() => {
                later.clear();
                continue;
            }
            done = take(client, &key, &part, direct) => done,
        };
        match done {
            Ok(()) => {
                later.remove(&part.blob);
                *lock(&translator.trouble) = None;
                client.emit(Event::Languages);
                // Letters that are on the screen may have been waiting for it.
                let mut queue = lock(&translator.queue);
                queue.anew();
                let chats: Vec<u32> = queue.shown.iter().map(|(chat, _)| *chat).collect();
                chats.into_iter().for_each(|chat| queue.look(chat));
                translator.seen.notify_one();
            }
            Err(e) => {
                let pause = later.get(&part.blob).map_or(PAUSES.0, |(_, pause)| *pause);
                later.insert(part.blob, (Instant::now() + pause, (2 * pause).min(PAUSES.1)));
                // Not found: the person has just given the language up.
                if !matches!(e, ClientError::NoNetwork | ClientError::NotFound) {
                    *lock(&translator.trouble) = Some(e);
                    client.emit(Event::Languages);
                }
            }
        }
    }
}

/// The list of a newer program names other files: what has not come whole yet begins anew, for the old ones may be gone.
fn renew(client: &Client) -> Result<()> {
    let all = client.catalogue();
    client.db.write(|t| {
        for (key, tongue) in t.scan::<Tongue>(&m::tongues())? {
            let (from, to) = &tongue.way;
            let now = all.files(from, to);
            let same = tongue.files.iter().map(|part| &part.file).eq(now.iter().copied());
            if !tongue.ready() && !same {
                drop_way(t, &key, &tongue)?;
                if !now.is_empty() {
                    want(t, &all, (from, to), tongue.direct)?;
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
        let refused = |e: std::io::Error| e.kind() == std::io::ErrorKind::InvalidData;
        let mut rest = rest
            .map_err(|e| if refused(e) { ClientError::Refused } else { ClientError::NoNetwork })?;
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
                match client.db.write(|t| files::write(t, blob, at as usize, &some)) {
                    // The disk has lost the piece it goes on from.
                    Err(ClientError::Db(DbError::Damaged)) => {
                        client.db.write(|t| again(t, key, blob))?;
                        return Err(ClientError::NoNetwork);
                    }
                    done => done?,
                }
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
        let some = match client.read_part(blob, at, PORTION as u32, |_| true) {
            // The disk has lost it: then it is as if something else had come.
            Err(ClientError::Db(DbError::Damaged)) => break,
            some => some?,
        };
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
        a.speaks(vec!["ru_RU".into()]);
        a.take_tongue("cs", false).unwrap();
        a.take_tongue("de", false).unwrap();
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
        assert!(offer("en").read == Some(0) && offer("en").own < Some(2000));
        assert_eq!(offer("cs").name, "Čeština");
        assert!(offer("cs").read == Some(600_000) && offers.len() == 4);
        assert!(offer("ru").own > Some(600_000));

        // Nobody translates into Kazakh, and many of those who speak it know Russian. A language of the system goes first.
        assert_eq!(a.tongues().unwrap(), (None, vec![]));
        a.speaks(vec!["kk_KZ.UTF-8".into(), "de_DE".into()]);
        assert_eq!(
            (a.tongues().unwrap(), a.near_tongues()),
            ((None, vec![]), vec!["de".into(), "ru".into(), "en".into()])
        );
        assert_eq!(a.take_tongue("cs", false).err(), Some(ClientError::NoLanguage));
        assert_eq!(a.set_tongue("xx", None).err(), Some(ClientError::BadInput));
        a.set_tongue("de", None).unwrap();
        assert_eq!(a.tongues().unwrap(), (Some("de".into()), vec![]));
        a.db.write(strip).unwrap();
        a.speaks(vec!["ru".into()]);
        assert_eq!(a.tongues().unwrap(), (Some("ru".into()), vec![]));
        assert_eq!(a.take_tongue("xx", false).err(), Some(ClientError::BadInput));
        assert_eq!(a.tongues().unwrap().1, vec![]);

        // The site breaks off halfway each time, and what has come stays. The general package comes with the first language.
        std::fs::write(dir.0.join("net/broken"), "").unwrap();
        a.take_tongue("cs", false).unwrap();
        let running = a.clone();
        let run = tokio::spawn(async move { running.run().await });
        let general = || a.tongues().unwrap().1.remove(0);
        let half = until("a half", || Some(general()).filter(|had| had.got > 300_000)).await;
        assert!(half.own && !half.ready && half.got < half.size && half.code == "ru");
        assert_eq!(a.tongue_trouble(), None, "no network is no trouble");
        std::fs::remove_file(dir.0.join("net/broken")).unwrap();
        a.take_tongue(MIDDLE, false).unwrap();
        let had = until("both", || here(&a)).await;
        let known = |had: &Had| (had.code.clone(), had.own, had.got == had.size);
        let known: Vec<_> = had.iter().map(known).collect();
        assert_eq!(known, [("ru".into(), true, true), ("cs".into(), false, true)]);
        // Our own language is the general package, and nothing is read in it.
        a.take_tongue("ru", false).unwrap();
        assert_eq!(a.tongues().unwrap().1.len(), 2);
        // Nobody reads in a locked database which languages these are.
        let mut keys = ["en ru", "cs en"].map(|way| m::tongue(&a.db.name(way.as_bytes()).unwrap()));
        keys.sort_unstable();
        assert_eq!(a.db.write(|t| t.keys(&m::tongues())).unwrap(), keys);
        assert!(!keys.iter().any(|key| key.windows(5).any(|some| some == b"en ru")));

        // Nobody gets to the site through Tor. What had been asked for so comes directly as soon as the person wants it.
        std::fs::write(dir.0.join("net/walled"), "").unwrap();
        a.take_tongue("de", false).unwrap();
        until("a refusal", || a.tongue_trouble().filter(|e| *e == ClientError::Refused)).await;
        let german = || a.tongues().unwrap().1.into_iter().find(|had| had.code == "de").unwrap();
        assert!(german().got == 0 && !german().direct && !general().direct);
        a.take_tongue("de", true).unwrap();
        until("past Tor", || german().ready.then_some(())).await;
        assert!(german().direct && !general().direct);
        std::fs::remove_file(dir.0.join("net/walled")).unwrap();
        a.remove_tongue("de").unwrap();

        // Something else came in place of the file: it is never used.
        std::fs::write(dir.0.join("net/spoiled"), "").unwrap();
        a.take_tongue("de", false).unwrap();
        until("the trouble", || a.tongue_trouble().filter(|e| *e == ClientError::BadLanguage))
            .await;
        assert!(german().got == 0 && !german().ready);
        std::fs::remove_file(dir.0.join("net/spoiled")).unwrap();
        a.take_tongue("de", false).unwrap();
        until("German", || here(&a)).await;
        assert_eq!(a.tongue_trouble(), None);

        // A copy has none of it, and what is removed leaves nothing behind.
        let copy = dir.0.join("copy");
        a.export_backup(&copy).unwrap();
        assert!(std::fs::metadata(&copy).unwrap().len() < 300_000);
        a.set_tongue("en", None).unwrap();
        let codes = || a.tongues().unwrap().1.into_iter().map(|had| had.code).collect::<Vec<_>>();
        assert_eq!(codes(), ["de", "cs"], "the package into Russian has gone");
        a.set_tongue("en", Some(false)).unwrap();
        until("the detector alone", || here(&a)).await;
        assert!(general().own && general().code == "en" && general().size < 2000);
        for code in ["cs", "de", MIDDLE] {
            a.remove_tongue(code).unwrap();
        }
        assert_eq!(a.tongues().unwrap(), (Some("en".into()), vec![]));
        for left in [m::tongues(), m::blobs(), vec![b'a']] {
            assert!(a.db.write(|t| t.keys(&left)).unwrap().is_empty());
        }
        run.abort();
    }

    /// A file that does not come does not hold up the others.
    #[tokio::test]
    async fn one_bad_file_is_not_waited_for() {
        let (dir, a, _) = setup("bad file");
        a.speaks(vec!["ru".into()]);
        std::fs::write(dir.0.join("net/no cs en"), "").unwrap();
        a.take_tongue("cs", false).unwrap();
        let running = a.clone();
        let run = tokio::spawn(async move { running.run().await });
        until("Czech has failed", || a.tongue_trouble()).await;
        a.take_tongue("de", false).unwrap();
        until("German", || {
            a.tongues().unwrap().1.into_iter().find(|had| had.code == "de" && had.ready)
        })
        .await;
        *lock(&a.translator.trouble) = None;
        until("Czech is asked for again", || a.tongue_trouble()).await;

        // It has become the own language meanwhile, and its row still comes the way that was said for it.
        a.set_tongue("cs", Some(false)).unwrap();
        a.take_tongue("cs", true).unwrap();
        let ways = a.tongues().unwrap().1.into_iter().filter(|had| had.code == "cs");
        let ways: Vec<_> = ways.map(|had| (had.own, had.direct)).collect();
        assert_eq!(ways, [(true, false), (false, true)]);
        run.abort();
    }

    #[test]
    fn another_usual_language_has_short_letters_looked_at_again() {
        let mut queue = Queue { shown: vec![(1, vec![5, 6]), (2, vec![7])], ..Queue::default() };
        queue.idle.extend([(1, 5), (1, 6), (2, 7)]);
        queue.usual(1, None);
        queue.usual(1, None);
        assert_eq!(queue.letters, []);
        queue.usual(1, Some("cs"));
        assert_eq!(queue.letters, [(1, 5), (1, 6)]);
        assert!(queue.idle.contains(&(2, 7)));
    }

    #[tokio::test]
    async fn letters_are_translated_as_they_come_on_the_screen() {
        let (_dir, a, b, run) = learned("turned").await;
        let say = |text: &Styled| {
            b.send_text(1, text.clone()).unwrap();
            carry(&b, &a);
        };
        let quiet = || tokio::time::sleep(Duration::from_millis(100));
        say(&"Ahoj, jak se máš?".into());
        // Nothing was asked for yet.
        read(&a, 1, u64::MAX);
        quiet().await;
        assert_eq!((last(&a).translation, a.chat_tongue(1).unwrap()), (None, None));

        // By hand.
        let (seq, oldest) = (last(&a).seq, a.messages(1, 1).unwrap()[0].seq);
        assert_eq!(a.translate(1, seq).unwrap(), None);
        assert_eq!(shown(&a).unwrap(), "Привет, как дела?");
        a.show_original(1, seq, true).unwrap();
        assert!(shown(&a).is_none() && last(&a).translation.is_some());
        a.translate(1, seq).unwrap();
        assert_eq!(shown(&a).unwrap(), "Привет, как дела?");
        assert_eq!(a.show_original(1, seq + 9, true).err(), Some(ClientError::NotFound));

        // Switched on in the chat: what was there before is translated too, and then whatever is shown.
        say(&"Uvidíme se večer".into());
        a.set_chat_tongue(1, true).unwrap();
        let heard = a.chat_tongue(1).unwrap().unwrap();
        assert_eq!((heard.language.as_deref(), heard.missing), (Some("cs"), None));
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
        let links = msg.links();
        assert_eq!((links.len(), &*links[0].address), (1, "https://a.org/x"));

        // What was further up when it was switched on stays as it is, though it comes on the screen.
        a.db.write::<_, DbError>(|t| {
            let (key, corner) = (m::message(1, oldest), m::corner(1));
            let msg: Message = t.get(&key)?.unwrap();
            t.put(&key, &Message { translation: None, ..msg })?;
            let now: Corner = t.get(&corner)?.unwrap();
            t.put(&corner, &Corner { tongue: Some(oldest + 1), ..now })
        })
        .unwrap();
        // Its turn from the switching on may not have come yet.
        lock(&a.translator.queue).first.clear();
        a.on_screen(1, [oldest]);
        assert!(!lock(&a.translator.queue).letters.contains(&(1, oldest)));
        quiet().await;
        assert!(a.letters(1, [oldest]).unwrap()[0].translation.is_none());

        // In our language, in none that we have, and without words: nothing happens.
        for text in ["Привет, что нового?", "שלום", "👍 12:30"] {
            say(&text.into());
            read(&a, 1, u64::MAX);
            let seq = last(&a).seq;
            // And nobody looks for its language again at the next glance.
            until(text, || lock(&a.translator.queue).idle.contains(&(1, seq)).then_some(())).await;
            assert_eq!(a.translate(1, seq).err(), Some(ClientError::NoLanguage), "{text}");
            assert_eq!(last(&a).translation, None);
        }
        a.send_text(1, "Ahoj, jak se máš?").unwrap();
        read(&a, 1, u64::MAX);
        // English needs no more than the general package.
        say(&"See you tonight".into());
        read(&a, 1, u64::MAX);
        assert_eq!(until("English", || shown(&a)).await, "Увидимся вечером");
        // A very long letter waits for the person.
        say(&"Uvidíme se večer. ".repeat(300).into());
        read(&a, 1, u64::MAX);
        quiet().await;
        let left = a.messages(1, 3).unwrap().into_iter().filter(|m| m.translation.is_none());
        assert_eq!(left.map(|m| m.outgoing).collect::<Vec<_>>(), [true, false]);
        let seq = last(&a).seq;
        a.translate(1, seq).unwrap();
        assert!(shown(&a).is_some());

        // The page of the contact finds another usual language first: what was put aside is looked at again.
        run.abort();
        let _ = run.await;
        let mut queue = lock(&a.translator.queue);
        queue.usual.insert(1, None);
        queue.idle.insert((1, seq));
        drop(queue);
        a.on_screen(1, [seq]);
        assert!(a.translator.next().is_none());
        a.chat_tongue(1).unwrap();
        assert_eq!(a.translator.next(), Some((1, seq)));
    }

    /// The language of a chat is chosen while it is still being downloaded: its letters wait for it and are not taken for English.
    #[tokio::test]
    async fn letters_wait_for_a_language_on_its_way() {
        let (dir, a, b) = friends("wait");
        b.send_text(1, "Ahoj, jak se máš?").unwrap();
        carry(&b, &a);
        let seq = last(&a).seq;
        // Without the general package nobody can tell the language.
        let missing = || a.chat_tongue(1).unwrap().unwrap().missing;
        assert_eq!(a.translate(1, seq).unwrap().as_deref(), Some(MIDDLE));
        a.speaks(vec!["ru".into()]);
        assert_eq!(a.translate(1, seq).unwrap().as_deref(), Some(MIDDLE));
        a.set_chat_tongue(1, true).unwrap();
        // From the page of the contact back to the chat, and the letter is further up now: it was there when it was switched on.
        a.on_screen(1, []);
        assert_eq!(missing().as_deref(), Some(MIDDLE));
        a.take_tongue(MIDDLE, false).unwrap();
        assert_eq!(a.translate(1, seq).err(), Some(ClientError::Coming));
        let running = a.clone();
        let run = tokio::spawn(async move { running.run().await });
        until("our own", || here(&a)).await;
        // Now it is known what is missing, and nothing has been translated from another language instead.
        assert_eq!(missing().as_deref(), Some("cs"));
        assert_eq!(a.translate(1, seq).unwrap().as_deref(), Some("cs"));
        std::fs::write(dir.0.join("net/walled"), "").unwrap();
        a.take_tongue("cs", false).unwrap();
        assert_eq!(a.translate(1, seq).err(), Some(ClientError::Coming));
        assert_eq!((missing(), last(&a).translation), (None, None));
        // It comes, and nobody has to touch anything.
        std::fs::remove_file(dir.0.join("net/walled")).unwrap();
        a.take_tongue("cs", false).unwrap();
        assert_eq!(until("translated", || shown(&a)).await, "Привет, как дела?");

        // A letter given up for its work is not begun again each time it is seen.
        b.send_text(1, format!("See you tonight. {}", "the day ".repeat(WORK / 2 - 150))).unwrap();
        b.send_text(1, "a\n".repeat(WORK + 1)).unwrap();
        carry(&b, &a);
        a.set_chat_tongue(1, true).unwrap();
        let done = until("given up", || last(&a).translation).await;
        assert_eq!((done.text, &*done.from), (None, "en"));
        let other = a.messages(1, 2).unwrap().remove(0);
        assert!(
            until("the other one", || a.letters(1, [other.seq]).unwrap().pop()?.translation)
                .await
                .text
                .is_some()
        );
        a.translate(1, last(&a).seq).unwrap();
        assert!(shown(&a).is_some());
        // Of a letter that is gone nothing stays.
        let seq = last(&a).seq;
        a.remove_message(1, seq).unwrap();
        assert_eq!(a.translate(1, seq).err(), Some(ClientError::NotFound));
        run.abort();
    }

    /// Two may translate the same letter at once, and the person has looked at the first and wants the original.
    #[tokio::test]
    async fn a_late_translation_changes_nothing() {
        let (_dir, a, b, run) = learned("late").await;
        b.send_text(1, "Ahoj, jak se máš?").unwrap();
        carry(&b, &a);
        let seq = last(&a).seq;
        let engines = lock(&a.translator.engines);
        let other = a.clone();
        let second = std::thread::spawn(move || other.turn(1, seq, true));
        // It has read the letter and waits for the engine.
        std::thread::sleep(Duration::from_millis(300));
        let first = Translation {
            from: "cs".into(),
            to: "ru".into(),
            text: Some("Привет".into()),
            original: true,
        };
        a.db.write::<_, DbError>(|t| {
            let msg: Message = t.get(&m::message(1, seq))?.unwrap();
            t.put(&m::message(1, seq), &Message { translation: Some(first.clone()), ..msg })
        })
        .unwrap();
        drop(engines);
        second.join().unwrap().unwrap();
        assert_eq!(last(&a).translation, Some(first));
        // After the end of the session nobody waits for a letter, not even one asked for by hand.
        run.abort();
        let _ = run.await;
        b.send_text(1, "Uvidíme se večer").unwrap();
        carry(&b, &a);
        assert_eq!(a.translate(1, last(&a).seq).unwrap(), None);
        assert_eq!(last(&a).translation, None);
    }

    /// The console prints the letters of all chats one after another.
    #[tokio::test]
    async fn letters_of_several_chats_are_translated_in_turn() {
        let (_dir, a, _, run) = learned("both").await;
        let on = |chat: u32, tongue: Option<u64>| {
            let corner = Corner { tongue, ..Corner::default() };
            a.db.write::<_, DbError>(|t| t.put(&m::corner(chat), &corner)).unwrap();
        };
        on(1, Some(0));
        on(7, Some(0));
        run.abort();
        let _ = run.await;
        a.wish(1, [1, 2].into_iter());
        a.wish(7, [5].into_iter());
        a.wish(1, [3, 2].into_iter());
        let next = || a.translator.next();
        assert_eq!(
            [next(), next(), next(), next()],
            [Some((1, 3)), Some((1, 2)), Some((7, 5)), None]
        );
        assert_eq!(lock(&a.translator.queue).shown, [(7, vec![5]), (1, vec![2, 3])]);
        // Switched off in one of them.
        on(7, None);
        a.wish(7, [6].into_iter());
        let sees = |chat, seq| a.translator.sees(chat, seq);
        assert!(next().is_none() && sees(1, 3) && !sees(1, 1) && !sees(7, 6));
        // Away for a moment, and back: nobody reports the same letters anew.
        a.set_active(None);
        assert!(!sees(1, 3));
        a.set_active(Some(1));
        assert!(sees(1, 3) && next() == Some((1, 3)));
        a.set_active(None);
        a.set_active(Some(7));
        a.set_active(Some(1));
        assert!(!sees(1, 3), "another chat was open in between");
    }

    #[tokio::test]
    async fn a_hidden_chat_is_left_alone() {
        let (_dir, a, b, run) = learned("veil").await;
        b.send_text(1, "Ahoj, jak se máš?").unwrap();
        carry(&b, &a);
        let seq = last(&a).seq;
        a.hide(1, "длинный пароль").unwrap();
        assert_eq!(a.translate(1, seq).err(), Some(ClientError::NotFound));
        assert_eq!(a.set_chat_tongue(1, true).err(), Some(ClientError::NotFound));
        assert!(a.reveal("длинный пароль").unwrap());
        a.set_chat_tongue(1, true).unwrap();
        until("revealed", || shown(&a)).await;
        // The engines leave the memory with the last one who needed them, and come again.
        assert_eq!(lock(&a.translator.engines).all.len(), 2);
        run.abort();
        let _ = run.await;
        assert_eq!(a.translator.next(), None);
    }

    /// A file that was changed on the disk or by a newer list never comes to the engine.
    #[tokio::test]
    async fn a_file_is_compared_each_time_it_is_read() {
        let (_dir, a, _) = setup("compared");
        a.speaks(vec!["ru".into()]);
        a.take_tongue(MIDDLE, false).unwrap();
        let key = m::tongue(&a.db.name(b"en ru").unwrap());
        let now = || a.db.get::<Tongue>(&key).unwrap().unwrap();
        let change = |f: &dyn Fn(&mut Part)| {
            let mut tongue = now();
            tongue.files.iter_mut().for_each(f);
            a.db.write::<_, DbError>(|t| t.put(&key, &tongue)).unwrap();
        };
        assert!(a.detector().unwrap().is_none());
        assert_eq!(a.engine("en", "ru").err(), Some(ClientError::Coming));
        let (blob, size) = (now().files[1].blob, now().files[1].file.size);
        a.db.write(|t| files::write(t, blob, 0, &vec![7; size as usize])).unwrap();
        change(&|part| part.whole = true);
        assert_eq!(a.engine("en", "ru").err(), Some(ClientError::Coming));
        assert!(!here(&a).is_some_and(|had| had[0].ready) && a.file_size(blob).unwrap() == 0);
        // A piece that the disk has lost is the same as a wrong one.
        a.db.write(|t| files::write(t, blob, 0, &vec![7; size as usize])).unwrap();
        a.db.write::<_, DbError>(|t| t.del(&m::piece(blob, 1))).unwrap();
        change(&|part| part.whole = true);
        assert_eq!(a.engine("en", "ru").err(), Some(ClientError::Coming));
        assert!(!now().ready());
        // So is one whose header it has spoiled: it begins anew under the same number.
        a.db.write(|t| files::write(t, blob, 0, &vec![7; size as usize])).unwrap();
        change(&|part| part.whole = true);
        a.db.write(|t| t.put(&m::blob(blob), &())).unwrap();
        a.db.write(|t| files::sweep(t, false)).unwrap();
        assert!(!now().ready() && a.file_size(blob).unwrap() == 0);
        // The list names another file now: the unfinished one begins anew.
        change(&|part| part.file.size = 5);
        renew(&a).unwrap();
        assert!(now().files[1].blob != blob && now().files[1].file.size == 600_000);
        assert!(!a.db.has(&m::blob(blob)).unwrap());
    }

    /// Looking through letters that need nothing does not keep the engines in the memory.
    #[tokio::test]
    async fn idle_engines_leave() {
        let (_dir, a, b, run) = learned("idle").await;
        b.send_text(1, "Ahoj, jak se máš?").unwrap();
        carry(&b, &a);
        a.set_chat_tongue(1, true).unwrap();
        until("translated", || shown(&a)).await;
        lock(&a.translator.engines).used = Some(Instant::now() - IDLE);
        until("empty", || {
            a.wish(1, [last(&a).seq].into_iter());
            lock(&a.translator.engines).all.is_empty().then_some(())
        })
        .await;
        run.abort();
    }
}
