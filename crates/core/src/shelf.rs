//! The list of chats: pinned, hidden by password, and search over letters.
//!
//! A hidden chat lives like any other, but for the interface it does not exist until its password is given. This protects
//! against someone who looks into an open program, not against someone who has the database key.

use std::collections::{HashMap, HashSet};

use msgr_guard::Secret;
use msgr_net::crypto::Key;
use zeroize::Zeroizing;

use crate::blocked;
use crate::client::{Client, ClientError, Event, Result, chats, now_ms};
use crate::db::{DbError, argon2id};
use crate::model::{self as m, Body, Channel, Corner, Fading, Group, Kind, Message};
use crate::stories::Loaded;

/// Anything shorter, and an ordinary search would keep opening what is hidden.
pub const MIN_HIDDEN: usize = 6;
const MAX_FOUND: usize = 200;

/// What is going on with the chats in the list right now.
pub(crate) struct Shelf {
    corners: HashMap<u32, Corner>,
    revealed: HashSet<u32>,
}

impl Shelf {
    pub fn pinned(&self, chat: u32) -> bool {
        self.corners.get(&chat).is_some_and(|c| c.pinned)
    }

    pub fn hidden(&self, chat: u32) -> bool {
        self.corners.get(&chat).is_some_and(|c| c.hidden.is_some())
    }

    /// Hidden, and the password has not been given.
    pub fn veiled(&self, chat: u32) -> bool {
        self.hidden(chat) && !self.revealed.contains(&chat)
    }
}

pub struct Found {
    pub chat: u32,
    pub message: Message,
    /// A line for the list of finds: the whole letter or, if it is long, the place with what was found.
    pub excerpt: String,
}

/// An excerpt around what was found, by whole words: a long letter must not take up the whole list. `shown` is the same text
/// with its hidden words covered: they are found and not told.
fn excerpt(text: &str, shown: &str, words: &str) -> String {
    const BEFORE: usize = 24;
    const WHOLE: usize = 80;
    let line = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let (text, shown, words) = (line(text), line(shown), line(words));
    let all: Vec<char> = text.chars().collect();
    if all.len() <= WHOLE {
        return shown;
    }
    // One capital may give several lowercase letters, so each remembers its own.
    let low: Vec<(char, usize)> =
        all.iter().enumerate().flat_map(|(i, c)| c.to_lowercase().map(move |c| (c, i))).collect();
    let want: Vec<char> = words.chars().collect();
    let hit = |w: &&[(char, usize)]| w.iter().map(|(c, _)| c).eq(&want);
    let hit = low.windows(want.len().max(1)).find(hit);
    let (at, end) =
        hit.map_or((0, 0), |w| (w.first().map_or(0, |c| c.1), w.last().map_or(0, |c| c.1 + 1)));
    let space = |from: usize, to: usize| all.get(from..to).unwrap_or_default().iter();
    // A long match needs the room more than the words before it.
    let mut from = at.saturating_sub(BEFORE.min(WHOLE.saturating_sub(end - at)));
    if from > 0 {
        // A word that did not fit whole is skipped.
        from = space(from, at).position(|c| *c == ' ').map_or(from, |n| from + n + 1);
    }
    let mut to = (from + WHOLE).min(all.len());
    if to < all.len() {
        to = space(end, to).rposition(|c| *c == ' ').map_or(to, |n| end + n);
    }
    let part: String = shown.chars().skip(from).take(to - from).collect();
    let dots = |cut: bool| if cut { "…" } else { "" };
    format!("{}{part}{}", dots(from > 0), dots(to < all.len()))
}

fn chat_of(key: &[u8]) -> u32 {
    key.get(1..5).and_then(|id| id.try_into().ok()).map_or(0, u32::from_be_bytes)
}

impl Client {
    pub(crate) fn shelf(&self) -> Result<Shelf> {
        Ok(self.shelf_of(self.db.scan(&m::corners())?))
    }

    pub(crate) fn shelf_of(&self, corners: Vec<(Vec<u8>, Corner)>) -> Shelf {
        let corners = corners.into_iter().map(|(key, c)| (chat_of(&key), c)).collect();
        Shelf { corners, revealed: self.live().revealed.clone() }
    }

    /// A hidden chat does not exist for the program until its password is named.
    pub(crate) fn shown(&self, chat: u32) -> Result<()> {
        self.stands(chat, false)
    }

    /// Whether the chat is `hidden` now, as was thought when it was to be deleted. Asked in the transaction: the wait for
    /// one may last for seconds, and meanwhile the person may hide a chat or bring it back.
    pub(crate) fn stands(&self, chat: u32, hidden: bool) -> Result<()> {
        if self.shelf()?.veiled(chat) == hidden { Ok(()) } else { Err(ClientError::NotFound) }
    }

    pub(crate) fn change_corner(&self, chat: u32, f: impl FnOnce(&mut Corner)) -> Result<()> {
        self.db.write(|t| {
            let [person, group, channel] = chats(chat);
            if !t.has(&person)? && !t.has(&group)? && !t.has(&channel)? {
                return Err(ClientError::NotFound);
            }
            let mut corner: Corner = t.get(&m::corner(chat))?.unwrap_or_default();
            let was = corner.hidden.is_some();
            f(&mut corner);
            t.put(&m::corner(chat), &corner)?;
            blocked::note(self, t, (!was && corner.hidden.is_some()).then_some(chat))
        })?;
        self.emit(Event::Contacts);
        Ok(())
    }

    /// Pinned chats come first in the list.
    pub fn pin(&self, chat: u32, on: bool) -> Result<()> {
        self.shown(chat)?;
        self.change_corner(chat, |c| c.pinned = on)
    }

    /// The password mark. One salt per database: otherwise the response time would show how many chats are hidden.
    fn hidden_mark(&self, password: &str) -> Result<Key> {
        let salt = self.identity.derive::<16>(&[b"msgr/v1/hidden"])?;
        // Computed for every search query, so cheaper than unlocking: the mark lies in the encrypted database.
        Ok(argon2id(password, &salt[..], 19 * 1024, 2)?.with(|mark| Zeroizing::new(*mark)))
    }

    /// Hides a chat under a password. Letters keep arriving.
    pub fn hide(&self, chat: u32, password: &str) -> Result<()> {
        // It is named in a search, which drops the spaces at the ends.
        let password = password.trim();
        if password.chars().count() < MIN_HIDDEN {
            return Err(ClientError::BadInput);
        }
        self.shown(chat)?;
        let mark = self.hidden_mark(password)?;
        // First out of sight: whoever draws the list on the event must not find it there.
        let (shown, veils) = {
            let mut live = self.live();
            (live.revealed.remove(&chat), live.veils)
        };
        let done = self.change_corner(chat, |c| c.hidden = Some(mark));
        if done.is_err() && shown {
            // Nothing has been written, so it is still open under the former password.
            let mut live = self.live();
            if live.veils == veils {
                live.revealed.insert(chat);
            }
        }
        done
    }

    /// Returns a chat to the common list for good.
    pub fn unhide(&self, chat: u32) -> Result<()> {
        self.shown(chat)?;
        self.change_corner(chat, |c| c.hidden = None)?;
        // It is no longer among those that `conceal` hides.
        self.live().revealed.remove(&chat);
        Ok(())
    }

    /// Shows the chats hidden with this password, until `conceal`. `false` means there are none.
    pub fn reveal(&self, password: &str) -> Result<bool> {
        self.reveal_since(password, self.veils())
    }

    /// How many times the hidden chats were hidden again.
    pub fn veils(&self) -> u64 {
        self.live().veils
    }

    /// The same, unless they were hidden again after the person had typed the password, when there were `before` such times:
    /// the work may begin later than that.
    pub fn reveal_since(&self, password: &str, before: u64) -> Result<bool> {
        let password = password.trim();
        if password.chars().count() < MIN_HIDDEN {
            return Ok(false);
        }
        let mark = self.hidden_mark(password)?;
        let all = self.db.scan::<Corner>(&m::corners())?.into_iter();
        let ours = all.filter(|(_, c)| c.hidden.as_ref() == Some(&mark));
        let ours: Vec<u32> = ours.map(|(key, _)| chat_of(&key)).collect();
        if ours.is_empty() {
            return Ok(false);
        }
        {
            let mut live = self.live();
            // While the mark was being computed, the program left the screen: there is nobody to show to.
            if live.veils != before {
                return Ok(false);
            }
            live.revealed.extend(ours);
        }
        self.emit(Event::Contacts);
        Ok(true)
    }

    /// The app left the screen: hidden chats are hidden again. `true` if they were on display.
    pub fn conceal(&self) -> bool {
        // Not from the database: it can be busy for seconds, and the screen waits for this. A chat deleted since still counts
        // once: a dialog may be left of it.
        let any = {
            let mut live = self.live();
            live.veils += 1;
            !std::mem::take(&mut live.revealed).is_empty()
        };
        if any {
            self.emit(Event::Contacts);
        }
        any
    }

    /// The chats that are hidden right now, for [`Self::drop_hidden`] and not for the screen.
    pub fn veiled(&self) -> Result<Vec<u32>> {
        let shelf = self.shelf()?;
        Ok(shelf.corners.keys().copied().filter(|id| shelf.veiled(*id)).collect())
    }

    /// The password is forgotten: deletes what was hidden when the question was asked and still is, letters and all. A
    /// chat on display then may have hidden since, and nobody meant that one. Does not say whether there was anything.
    pub fn drop_hidden(&self, chats: &[u32]) -> Result<()> {
        let mut chats = chats.to_vec();
        let group = |id: &u32| Ok::<_, DbError>(self.db.get::<Group>(&m::group(*id))?.is_some());
        // The leader is still to be told that we have left, and that goes through the contact with them.
        chats.sort_by_cached_key(|id| !group(id).unwrap_or(true));
        for id in chats {
            let done = if group(&id)? {
                self.drop_group(id, true)
            } else if self.db.get::<Channel>(&m::channel(id))?.is_some() {
                self.drop_channel(id, true)
            } else {
                self.drop_contact(id, true)
            };
            if matches!(done, Err(ClientError::NotFound)) {
                self.forget_mark(id)?;
            } else {
                done?;
            }
        }
        Ok(())
    }

    /// The chat could have been revealed after the question. Or it is an invitation that was taken back: there is nothing to
    /// delete but the mark, under which the next one would come unseen.
    fn forget_mark(&self, chat: u32) -> Result<()> {
        self.db.write(|t| {
            let gone = t.get::<Group>(&m::group(chat))?.is_some_and(|g| !g.shown);
            if gone && self.shelf()?.veiled(chat) {
                t.del(&m::corner(chat))?;
            }
            Ok(())
        })
    }

    /// Letters with these words, newest first; without `chat`, in all chats visible now.
    /// shortcut: goes through the whole history, a fraction of a second for 100 thousand letters; beyond that an index is
    /// needed.
    /// In memory only the newest ones found stay.
    pub fn search(&self, words: &str, chat: Option<u32>) -> Result<Vec<Found>> {
        let words = words.trim().to_lowercase();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let has = |msg: &Message| {
            let text = match &msg.body {
                Body::Text(text) => text.plain(),
                Body::List(list) => list.lines(),
                _ => return false,
            };
            text.to_lowercase().contains(&words)
        };
        let mut all = Vec::new();
        let newest = |all: &mut Vec<Found>| {
            all.sort_by_key(|f| std::cmp::Reverse((f.message.time_ms, f.message.seq)));
            all.truncate(MAX_FOUND);
        };
        self.look_through(chat, |chat, message| {
            if has(&message) {
                all.push(Found { chat, message, excerpt: String::new() });
            }
            if all.len() > 2 * MAX_FOUND {
                newest(&mut all);
            }
        })?;
        newest(&mut all);
        for found in &mut all {
            match &found.message.body {
                Body::Text(text) => found.excerpt = excerpt(&text.plain(), &text.veiled(), &words),
                Body::List(list) => {
                    let lines = list.lines();
                    found.excerpt = excerpt(&lines, &lines, &words);
                }
                _ => {}
            }
        }
        self.name_authors(all.iter_mut().map(|f| &mut f.message))?;
        Ok(all)
    }

    /// All photos, voices, videos and files of a chat that lie here, the earliest first. What opens only once is not among them.
    pub fn gallery(&self, chat: u32) -> Result<Vec<Message>> {
        self.shown(chat)?;
        let mut all = Vec::new();
        // What the disk has lost is not here either.
        let here: HashSet<_> =
            self.db.keys(&m::blobs())?.iter().map(|key| m::seq_of(key)).collect();
        self.look_through(Some(chat), |_, message| {
            if let Body::Media { kind, blob, ready: true, once: false, .. } = message.body
                && here.contains(&blob)
                && !matches!(kind, Kind::Sticker { .. } | Kind::Set { .. })
            {
                all.push(message);
            }
        })?;
        all.sort_by_key(|m| (m.time_ms, m.seq));
        self.name_authors(&mut all)?;
        Ok(all)
    }

    /// Every letter that may be shown now, one by one: all of them together may not fit in memory.
    fn look_through(&self, chat: Option<u32>, mut each: impl FnMut(u32, Message)) -> Result<()> {
        let shelf = self.shelf()?;
        let shown: HashSet<u32> = {
            let people = self.contacts()?.into_iter().map(|c| c.id);
            let groups = self.groups()?.into_iter().map(|g| g.id);
            people.chain(groups).chain(self.channels()?.into_iter().map(|c| c.id)).collect()
        };
        let now = now_ms();
        let prefix = chat.map_or_else(m::all_messages, m::messages);
        self.db.visit::<Message>(&prefix, |now_there, key, mut message| {
            let id = chat_of(key);
            // From the same moment: without its time it would look like one that stays.
            message.fading = now_there.get::<Fading>(&m::fading(id, message.seq))?;
            let over = message.fading.is_some_and(|f| f.over(&message, now));
            let unseen = message.fading.is_some_and(|f| f.unseen(&message));
            if !over && !unseen && shown.contains(&id) && !shelf.veiled(id) {
                each(id, message);
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Whether this file may be shown now, that of a letter, a story or a profile: numbers of files can be tried one by one.
    pub fn shows_file(&self, file: u64) -> Result<bool> {
        let faces = self.contacts()?.into_iter().map(|c| c.photo);
        let mut found = faces.chain([self.card()?.photo]).flatten().any(|face| face.blob == file)
            || self.my_stories()?.iter().any(|s| s.blob == file)
            || self.stories()?.iter().any(|s| s.state == Loaded::Ready(file));
        self.look_through(None, |_, m| {
            found |= matches!(m.body, Body::Media { blob, .. } if blob == file);
        })?;
        Ok(found)
    }

    /// How many of the latest letters must be read to see this one.
    pub fn depth(&self, chat: u32, seq: u64) -> Result<usize> {
        self.shown(chat)?;
        let all = self.db.keys(&m::messages(chat))?;
        Ok(all.iter().filter(|key| m::seq_of(key) >= seq).count())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::model::Spot;
    use crate::testkit::{friends, texts};

    #[test]
    fn long_letters_are_found_by_an_excerpt() {
        let excerpt = |text: &str, words: &str| excerpt(text, text, words);
        assert_eq!(excerpt("был и Митя\n и другие", "митя"), "был и Митя и другие");
        let long =
            format!("{}был там и Митя и другие {}", "начало ".repeat(30), "конец ".repeat(30));
        let short = excerpt(&long, "МИТЯ".to_lowercase().as_str());
        assert!(short.starts_with('…') && short.ends_with('…'), "{short}");
        assert!(
            short.contains("был там и Митя и другие") && short.chars().count() <= 82,
            "{short}"
        );
        // One capital gives two lowercase letters: the position does not shift, and a very long word is cut.
        let odd = format!("{}Митя {}", "İ".repeat(50), "я".repeat(200));
        let short = excerpt(&odd, "митя");
        assert!(short.contains("Митя") && short.chars().count() <= 82, "{short}");
        assert_eq!(excerpt(&"слово ".repeat(40), "нет такого").chars().count(), 78);
        let wide = "а".repeat(75);
        assert!(excerpt(&format!("{long}{wide} конец"), &wide).contains(&wide));
        // Hidden words are found where they are, and stay covered.
        let covered = long.replace("Митя", "▒▒▒▒");
        let short = super::excerpt(&long, &covered, "митя");
        assert!(short.contains("был там и ▒▒▒▒ и другие"), "{short}");
    }

    #[test]
    fn hidden_chat_is_nowhere_until_its_password_is_typed() {
        let (_dir, a, b) = friends("shelf");
        b.send_text(1, "Встреча у Маяка").unwrap();
        crate::testkit::carry(&b, &a);
        let seen = || {
            let found = a.search("маяк", None).unwrap().len();
            (a.contacts().unwrap().len(), found, a.search("маяк", Some(1)).unwrap().len())
        };
        assert_eq!(seen(), (1, 1, 1));
        assert_eq!(a.hide(1, "мало  ").err(), Some(ClientError::BadInput));
        a.hide(1, " тихий омут ").unwrap();
        assert_eq!(seen(), (0, 0, 0));
        // Letters keep arriving.
        b.send_text(1, "Маяк погас").unwrap();
        crate::testkit::carry(&b, &a);
        assert_eq!(seen(), (0, 0, 0));
        // Not even whoever remembers its number can look into it.
        let hidden = Some(ClientError::NotFound);
        a.send_text(1, "втайне").unwrap();
        assert_eq!((a.messages(1, 9).err(), a.draft(1).err()), (hidden, hidden));
        assert_eq!((a.newest(1).err(), a.is_here(1, 1).err()), (hidden, hidden));
        assert_eq!(
            (a.safety_code(1).err(), a.unhide(1).err(), a.pin(1, true).err()),
            (hidden, hidden, hidden)
        );
        assert_eq!((a.depth(1, 1).err(), a.status().waiting), (hidden, 0));
        assert!(a.is_busy(), "what has to be sent knows of it");
        assert_eq!((a.timer(1).err(), a.set_timer(1, 60).err()), (hidden, hidden));
        assert_eq!((a.rename(1, "Б").err(), a.set_verified(1, true).err()), (hidden, hidden));
        a.set_draft(1, "дописано на ходу").unwrap();
        assert!(!a.reveal("тихий").unwrap() && !a.reveal("тихий омут!").unwrap());
        assert_eq!(seen(), (0, 0, 0));
        assert!(a.reveal("тихий омут").unwrap() && a.contacts().unwrap()[0].hidden);
        assert_eq!((seen(), texts(&a).len(), a.status().waiting), ((1, 2, 2), 2, 1));
        assert_eq!(a.draft(1).unwrap().text, "дописано на ходу");
        a.conceal();
        assert_eq!(seen(), (0, 0, 0));
        // Left the screen while the password was still being checked: what is hidden must not be shown any more.
        let (start, over) = (a.live().veils, AtomicBool::new(false));
        let late = std::thread::scope(|s| {
            s.spawn(|| {
                while !over.load(Ordering::Relaxed) {
                    a.conceal();
                }
            });
            while a.live().veils == start {
                std::thread::yield_now();
            }
            let late = a.reveal("тихий омут");
            over.store(true, Ordering::Relaxed);
            late.unwrap()
        });
        assert_eq!((late, seen()), (false, (0, 0, 0)));
        let typed = a.veils();
        a.conceal();
        assert!(!a.reveal_since("тихий омут", typed).unwrap(), "left before the work began");
        a.reveal("тихий омут").unwrap();
        a.unhide(1).unwrap();
        assert!(!a.conceal(), "there is nothing to hide any more");
        a.hide(1, "тихий омут").unwrap();
        a.reveal("тихий омут").unwrap();
        assert!(a.conceal());
        a.reveal("тихий омут").unwrap();
        a.unhide(1).unwrap();
        assert_eq!(seen(), (1, 2, 2));
        a.pin(1, true).unwrap();
        assert!(a.contacts().unwrap()[0].pinned);
        assert_eq!(a.pin(9, true).err(), Some(ClientError::NotFound));
        let first = a.search("встреча", None).unwrap()[0].message.seq;
        assert_eq!(a.depth(1, first).unwrap(), 3);
        // Everything remembered about a chat goes away with it.
        let group = a.create_group("Поход", "Анна").unwrap();
        let channel = a.create_channel("Вести").unwrap();
        for id in [1, group, channel] {
            a.hide(id, "тихий омут").unwrap();
        }
        let open = a.create_group("На виду", "Анна").unwrap();
        let asked = a.veiled().unwrap();
        // It was on display when the question was asked, and has hidden only since.
        a.hide(open, "другое слово").unwrap();
        // Another one is brought back while the deletion waits for a backup to end.
        let ((busy, begun), (go, wait)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
        std::thread::scope(|s| {
            let a = &a;
            s.spawn(move || {
                let hold = |_: &mut crate::db::Tx<'_>| {
                    busy.send(()).unwrap();
                    wait.recv().unwrap();
                    Ok(())
                };
                a.db.write::<(), crate::db::DbError>(hold).unwrap();
            });
            begun.recv().unwrap();
            let gone = s.spawn(|| a.drop_hidden(&asked));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(a.reveal("тихий омут").unwrap());
            go.send(()).unwrap();
            gone.join().unwrap().unwrap();
        });
        assert_eq!((a.contacts().unwrap().len(), a.channels().unwrap().len()), (1, 1));
        a.conceal();
        a.drop_hidden(&asked).unwrap();
        assert!(a.reveal("другое слово").unwrap());
        a.reveal("тихий омут").unwrap();
        assert!(a.contacts().unwrap().is_empty() && a.channels().unwrap().is_empty());
        assert_eq!(a.groups().unwrap().iter().map(|g| g.id).collect::<Vec<_>>(), [open]);
        a.remove_group(open).unwrap();
        assert!(a.db.scan::<Corner>(&m::corners()).unwrap().is_empty());
    }

    #[test]
    fn a_file_can_be_asked_for_only_while_its_letter_is_shown() {
        let (_dir, a, _b) = friends("shown-file");
        a.send_media(1, vec![7; 100], crate::model::Kind::File).unwrap();
        let Body::Media { blob, .. } = a.messages(1, 1).unwrap()[0].body else { panic!() };
        assert!(a.shows_file(blob).unwrap() && !a.shows_file(blob + 1).unwrap());
        a.hide(1, "тихий омут").unwrap();
        assert!(!a.shows_file(blob).unwrap());
        a.reveal("тихий омут").unwrap();
        assert!(a.shows_file(blob).unwrap());
    }

    #[test]
    fn the_gallery_has_what_can_be_opened_again_from_the_earliest_on() {
        use crate::model::Kind;
        let (_dir, a, b) = friends("gallery");
        let send = |kind, once| a.answer_media(1, None, vec![7; 100], kind, once).unwrap();
        send(Kind::File, false);
        a.send_text(1, "между ними").unwrap();
        send(Kind::Voice { ms: 5 }, true);
        send(Kind::Voice { ms: 7 }, false);
        let kinds = || {
            let kind =
                |m: Message| if let Body::Media { kind, .. } = m.body { Some(kind) } else { None };
            a.gallery(1).unwrap().into_iter().map(kind).collect::<Vec<_>>()
        };
        assert_eq!(kinds(), [Some(Kind::File), Some(Kind::Voice { ms: 7 })]);
        // What the disk has lost is there no more, and the chat says so.
        crate::testkit::carry(&a, &b);
        let lost = b.gallery(1).unwrap().remove(0);
        let Body::Media { blob, .. } = lost.body else { panic!() };
        b.db.write(|t| crate::files::drop_blob(t, blob)).unwrap();
        assert_eq!(b.gallery(1).unwrap().len(), 1);
        let letter = b.messages(1, 10).unwrap().into_iter().find(|m| m.seq == lost.seq).unwrap();
        assert!(matches!(letter.body, Body::Media { ready: false, .. }));
        assert_eq!(letter.status, crate::model::MessageStatus::Failed);
        a.hide(1, "тихий омут").unwrap();
        assert_eq!(a.gallery(1).err(), Some(ClientError::NotFound));
    }

    #[test]
    fn hidden_words_are_found_and_stay_hidden() {
        let (_dir, a, _b) = friends("search-hidden");
        a.set_draft(1, "код **семь семь** ").unwrap();
        a.send_text(1, "код **семь семь**").unwrap();
        assert!(a.draft(1).unwrap().text.is_empty(), "the draft that was sent is forgotten");
        let found = a.search("семь", None).unwrap();
        assert_eq!(found[0].excerpt, "код ▒▒▒▒ ▒▒▒▒");
        let Body::Text(text) = &found[0].message.body else { panic!() };
        assert_eq!(text.plain(), "код семь семь");
    }

    /// Many that are over already do not push out the one that is still here.
    #[test]
    fn search_does_not_count_what_is_over() {
        let (_dir, a, _b) = friends("search-over");
        a.send_text(1, "маяк стоит").unwrap();
        let msg = a.messages(1, 1).unwrap().remove(0);
        a.db.write::<_, DbError>(|t| {
            for seq in 1000..1000 + 3 * MAX_FOUND as u64 {
                let status = crate::model::MessageStatus::Delivered;
                t.put(&m::message(1, seq), &Message { seq, status, ..msg.clone() })?;
                t.put(&m::fading(1, seq), &Fading { seconds: 1, since: Some(1) })?;
            }
            Ok(())
        })
        .unwrap();
        let found = |chat| a.search("маяк", chat).unwrap().iter().map(|f| f.message.seq).collect();
        let (all, one): (Vec<_>, Vec<_>) = (found(None), found(Some(1)));
        assert_eq!((all, one), (vec![msg.seq], vec![msg.seq]));
    }

    #[test]
    fn a_reply_quotes_the_letter_from_our_own_database() {
        let (_dir, a, b) = friends("reply");
        a.send_text(1, "Где встретимся?").unwrap();
        crate::testkit::carry(&a, &b);
        let asked = b.messages(1, 9).unwrap()[0].seq;
        b.answer_text(1, Some(asked), "У моста").unwrap();
        crate::testkit::carry(&b, &a);
        for (c, ours) in [(&a, true), (&b, false)] {
            let reply = c.messages(1, 9).unwrap().pop().unwrap();
            let quote = reply.quote.unwrap();
            assert_eq!(quote.outgoing, ours);
            assert_eq!(quote.body, Body::Text("Где встретимся?".into()));
        }
        // A place answers and is answered like any other letter.
        let spot = Spot { lat: 900_000_000, lon: -1_800_000_000, accuracy: 30 };
        let answered = a.messages(1, 1).unwrap()[0].seq;
        a.set_timer(1, 60).unwrap();
        a.send_spot(1, Some(answered), spot, false).unwrap();
        crate::testkit::carry(&a, &b);
        let got = b.messages(1, 9).unwrap().into_iter().find(|m| matches!(m.body, Body::Spot(_)));
        let got = got.unwrap();
        assert_eq!((&got.body, got.fading.unwrap().seconds), (&Body::Spot(spot), 60));
        assert_eq!(got.quote.unwrap().body, Body::Text("У моста".into()));
        let nowhere = Spot { lat: 900_000_001, ..spot };
        assert_eq!(a.send_spot(1, None, nowhere, false), Err(ClientError::BadInput));
        // The letter is gone, so the quote is gone too.
        b.db.write::<_, ClientError>(|t| {
            let msg = t.get(&m::message(1, asked))?.unwrap();
            crate::fading::erase(t, 1, &msg)
        })
        .unwrap();
        let replies = b.messages(1, 9).unwrap();
        let reply = replies.iter().find(|m| m.outgoing).unwrap();
        assert!(reply.reply.is_some() && reply.quote.is_none());
        assert_eq!(b.answer_text(1, Some(asked), "x").err(), Some(ClientError::NotFound));
    }
}
