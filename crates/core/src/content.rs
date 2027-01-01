//! §5: the content of a message, exactly 1025 bytes.

use msgr_net::crypto::{Bytes, Digest, Key, h384, short_hash};
use msgr_net::wire::{Reader, pad};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;
use zeroize::Zeroizing;

use crate::identity::Fingerprint;
use crate::model::{MailTo, Place, Spot, Sticker};
use crate::{Error, Result};
pub use msgr_pack::is_emoji;

/// In the kind of an attachment: to be seen once.
pub const ONCE: u8 = 0x80;
pub const CONTENT: usize = 1025;
pub const BODY: usize = CONTENT - 27;
const PART: usize = BODY - 2;
const MAX_PARTS: usize = 16;
pub const MAX_ACKS: usize = BODY / 16;
/// Content kinds "my address" and "new queue".
pub const PLACE: u8 = 5;
pub const QUEUE: u8 = 6;
/// §12: the member list, a letter to a group and group affairs.
pub const ROSTER: u8 = 7;
pub const GROUP: u8 = 8;
pub const AFFAIR: u8 = 9;
/// A disappearing letter, the timer of a two-person chat and a reaction.
pub const FADING: u8 = 10;
pub const TIMER: u8 = 11;
pub const REACTION: u8 = 12;
/// A reply to a letter.
pub const REPLY: u8 = 13;
/// "I took the code from your screen".
pub const MET: u8 = 14;
/// «This file is over»: taken back by its sender or not wanted by the one it was for.
pub const ENOUGH: u8 = 15;
/// Where the sender is, §9.4.
pub const SPOT: u8 = 16;
/// §15: a story, «I have seen it», an answer to one, and what a person says about themselves.
pub const STORY: u8 = 17;
pub const WATCHED: u8 = 18;
pub const ANSWER: u8 = 19;
pub const PROFILE: u8 = 20;
/// §9.6: a list with points, and which of them the sender has ticked.
pub const LIST: u8 = 21;
pub const TICKS: u8 = 22;
/// §9.7: a letter is pinned to the top of the chat or taken off it.
pub const PIN: u8 = 23;
/// §9.8: a sticker of the program itself.
pub const STICKER: u8 = 24;
/// In the kind of the text in an answer to a story: it is a reaction.
const REACTS: u8 = 0x80;
/// Points of a list: every one of them has a bit in `Body::Ticks`.
pub const MAX_POINTS: usize = 32;
/// Characters in a point or in the title. With four bytes in each of them the longest list still fits into the parts of
/// one letter to a group.
pub const POINT: usize = 100;
/// Characters in a description.
pub const ABOUT: usize = 64;
/// Characters of the name that a person gives themselves.
pub const OWN_NAME: usize = 16;
/// `seconds[4] | kind[1]` before a disappearing one.
const FADING_HEAD: usize = 5;
/// `to what[16] | kind[1]` before a reply.
const REPLY_HEAD: usize = 17;
/// `group[32] | epoch[4] | H of the list[48] | kind[1]` before a part of a text or an attachment.
const GROUP_HEAD: usize = 85;
/// A name in the list, bytes of UTF-8.
pub(crate) const NAME: usize = 128;

pub type MessageId = [u8; 16];

/// What replies and reactions call a letter. The author is part of it: the sender chooses the id, and a member of a group could
/// give a letter of their own the id of another's.
pub fn letter_tag(author: &Fingerprint, id: &MessageId) -> MessageId {
    short_hash(&[b"msgr/v1/letter", &author[..], id])
}
/// 24 bytes of the hash of the leader and the salt, and the salt itself: nobody can take the number of another's group
/// before its leader.
pub type GroupId = [u8; 32];
/// A place in the group: which invitation of this person it is (`u32`) and 12 random bytes. A late one from a past
/// membership does not touch the present one.
pub type Seat = [u8; 16];

pub fn group_id(leader: &Fingerprint, salt: &[u8; 8]) -> GroupId {
    let hash = h384(&[b"msgr/v1/group", &leader[..], salt]);
    let (mut id, mut from) = ([0; 32], hash.iter().take(24).chain(salt));
    id.fill_with(|| from.next().copied().unwrap_or_default());
    id
}

pub fn leads(leader: &Fingerprint, group: &GroupId) -> bool {
    group.last_chunk().is_some_and(|salt| group_id(leader, salt) == *group)
}

/// Which invitation this is, counting.
pub fn turn(seat: &Seat) -> u32 {
    seat.first_chunk().map_or(0, |b| u32::from_be_bytes(*b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Photo,
    Voice,
    Video,
    Circle,
    File,
    /// A place to be seen once: the file holds the 12 bytes of `Spot`.
    Spot,
    Sticker,
    /// A set of stickers: the name is that of the set, and `width` tells how many there are.
    Set,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Media {
    pub kind: MediaKind,
    /// To be seen once and then destroyed.
    pub once: bool,
    pub key: Key,
    pub size: u32,
    pub hash: Digest,
    pub duration_ms: u32,
    pub width: u16,
    pub height: u16,
    /// Goes over the wire with files only.
    pub name: String,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Body {
    /// A part of a text: the recipient glues them, so these are raw UTF-8 bytes.
    Text {
        part: u8,
        parts: u8,
        bytes: Vec<u8>,
    },
    Received(Vec<MessageId>),
    Media(Media),
    /// Where to look for the sender now.
    Place(Place),
    /// The sender asks to write to this queue from now on. The number grows: a late request must not bring back a forgotten
    /// queue.
    Queue {
        number: u32,
        secret: Key,
    },
    /// A part of the member list.
    Roster {
        part: u8,
        parts: u8,
        bytes: Vec<u8>,
    },
    /// A letter to a group: inside is a part of a text, an attachment or something this version does not know.
    Group {
        group: GroupId,
        epoch: u32,
        list: Digest,
        body: Box<Body>,
    },
    Affair(GroupId, Affair),
    /// A text or an attachment that will be erased this many seconds after it is read. The term travels in the letter
    /// itself: the letter could have overtaken the news about it.
    Fading {
        seconds: u32,
        body: Box<Body>,
    },
    /// A text or an attachment in reply to this letter. The letter itself is not here: everyone takes the quote from their own
    /// copy, so it cannot be forged, and what has disappeared does not stay in it. `to` is a `letter_tag`.
    Reply {
        to: MessageId,
        body: Box<Body>,
    },
    /// The timer for new letters of the chat, 0 means they do not disappear. The number grows with every change.
    Timer {
        number: u32,
        seconds: u32,
    },
    /// A reaction to the letter with this `letter_tag`; an empty one removes the previous one.
    Reaction {
        to: MessageId,
        emoji: String,
    },
    /// A part of a list, joined like a text: the title and then the points, a line each.
    List {
        part: u8,
        parts: u8,
        bytes: Vec<u8>,
    },
    /// Drawn by the program itself. One that does not have it shows the emoji.
    Sticker(Sticker),
    /// All that the sender has ticked now in the list with this `letter_tag`, the first point in the lowest bit.
    Ticks {
        to: MessageId,
        marks: u32,
    },
    /// The letter with this `letter_tag` stands at the top of the chat from now on, or no longer.
    Pin {
        to: MessageId,
        on: bool,
    },
    /// The invitation was read by a camera straight from our screen: this mark was visible only there.
    Met(Glimpse),
    /// The file of this letter is over: its sender took it back, or its reader does not want it.
    Enough(MessageId),
    Spot(Spot),
    /// A photo or a video for a day. The key is the same for everybody who is shown it, and there is one file for all.
    Story(Media),
    /// The sender has seen this story of ours. When, says the time of the letter.
    Watched(MessageId),
    /// A text or a smile about a story. The story itself is not here: each side shows its own copy while it has one.
    Answer {
        story: MessageId,
        reaction: bool,
        body: Box<Body>,
    },
    Profile(Profile),
    /// A type from a future version: we acknowledge it but do not show it.
    Unknown,
}

/// What a person says about themselves to those they know.
#[derive(Clone, PartialEq, Eq)]
pub struct Profile {
    /// Grows with every change: an older one that comes late changes nothing.
    pub number: u32,
    /// Seconds: when the photo was set.
    pub since: u32,
    pub about: String,
    /// Empty: they have given none.
    pub name: String,
    pub photo: Option<Media>,
}

/// A mark that changes on the invitation screen every half a minute.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Glimpse {
    pub slot: u32,
    pub tag: [u8; 16],
}

/// Group affairs, §12.
#[derive(Clone, PartialEq, Eq)]
pub enum Affair {
    /// The leader invites to a group with this name. Until consent, nobody is told about the person.
    Invite { seat: Seat, name: String },
    /// Consent; the person chooses their name in the group themselves.
    Accept { seat: Seat, name: String },
    /// Refusal or leaving, and from the leader, removal or disbanding.
    Leave { seat: Seat },
    /// Acquaintance through the leader: to the leader, whom to pass it to; to a member, whom it is from. An empty invitation
    /// asks to send a new one.
    Introduce { peer: Fingerprint, invite: Zeroizing<Vec<u8>> },
}

/// A member in the group list.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub peer: Fingerprint,
    pub leader: bool,
    pub name: String,
}

/// The whole member list, in ascending order of fingerprints. Its hash is H384 of these bytes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Roster {
    pub group: GroupId,
    pub epoch: u32,
    pub name: String,
    pub members: Vec<Entry>,
    /// How many seconds after being read letters disappear, 0 means they stay.
    pub timer: u32,
}

pub const MAX_MEMBERS: usize = 32;

/// `length[1] | UTF-8`.
pub(crate) fn put_name(out: &mut Vec<u8>, name: &str) {
    let end = name.floor_char_boundary(NAME);
    let name = name.get(..end).unwrap_or_default();
    // The length is at most NAME.
    out.push(name.len() as u8);
    out.extend_from_slice(name.as_bytes());
}

/// The name is shown next to others: a line break or a change of writing direction would forge the neighboring one.
pub(crate) fn unseen(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{fff9}'..='\u{fffb}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        // These are letters or marks, but nothing is drawn for them: a name of them alone looks empty.
        || matches!(c, '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}' | '\u{e0000}'..='\u{e007f}')
}

/// Whether nothing of the name would be seen: these marks only choose how the sign before them looks.
pub(crate) fn blank(name: &str) -> bool {
    let chooses = |c| matches!(c, '\u{180b}'..='\u{180f}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}');
    name.chars().all(|c| c.is_whitespace() || chooses(c))
}

/// How many of these marks may stand over or under one letter. Piled up, they cover the lines around. The first ones belong
/// to alphabets that never need more, and the letters of India and Burma take up to four.
fn piles(c: char) -> usize {
    match c {
        '\u{300}'..='\u{36f}'
        | '\u{483}'..='\u{489}'
        | '\u{e31}'
        | '\u{e34}'..='\u{e3a}'
        | '\u{e47}'..='\u{e4e}'
        | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}'
        | '\u{20d0}'..='\u{20ff}'
        | '\u{fe20}'..='\u{fe2f}' => 2,
        _ => 4,
    }
}

/// A point of a list or its title is one such line as well.
pub(crate) fn clean_point(text: &str) -> String {
    plain(text, POINT)
}

/// A description is one line of plain text: no line breaks, nothing invisible, single blanks, only so many marks over
/// one letter. Both sides do this, so whatever a changed program sends looks the same.
pub fn clean_about(text: &str) -> String {
    plain(text, ABOUT)
}

/// The name a person gives themselves, by the same rules.
pub fn clean_own_name(text: &str) -> String {
    plain(&unsigned(text), OWN_NAME)
}

/// Without the signs by which programs tell whom we have verified: a lock right after somebody's name would be taken for ours.
pub(crate) fn unsigned(text: &str) -> String {
    let mut after = false;
    let theirs = |c: &char| {
        let ours = matches!(
            c,
            '\u{1f50f}'
                ..='\u{1f513}' | '\u{1f6e1}' | '\u{2611}' | '\u{2705}' | '\u{2713}' | '\u{2714}'
        );
        // Keyboards put an invisible sign after some of them that asks for the coloured form.
        after = ours || after && matches!(c, '\u{fe00}'..='\u{fe0f}');
        !after
    };
    let left: String = text.chars().filter(theirs).collect();
    if blank(&left) { String::new() } else { left.trim().to_owned() }
}

/// One line without anything unseen, of up to `most` signs.
pub(crate) fn plain(text: &str, most: usize) -> String {
    // A mark that was thrown out may have kept others apart: they change places then, and the other side would throw out
    // one more.
    let mut line = once(text, most);
    loop {
        let next = once(&line, most);
        if next == line {
            return line;
        }
        line = next;
    }
}

fn once(text: &str, most: usize) -> String {
    let (mut line, mut marks) = (String::new(), 0);
    let seen =
        text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !unseen(*c));
    // One spelling for what looks the same. Most marks become a part of their letter then.
    for c in seen.nfc() {
        marks = if is_combining_mark(c) { marks + 1 } else { 0 };
        if marks <= piles(c) && !(c == ' ' && (line.is_empty() || line.ends_with(' '))) {
            line.push(c);
        }
    }
    let line: String = line.chars().take(most).collect();
    if blank(&line) { String::new() } else { line.trim_end().to_owned() }
}

pub(crate) fn read_name(r: &mut Reader<'_>) -> Result<String> {
    let len = r.u8()?;
    let name = std::str::from_utf8(r.take(len.into())?).map_err(|_| Error::Format)?;
    if blank(name) || usize::from(len) > NAME || name.chars().any(unseen) {
        return Err(Error::Format);
    }
    Ok(name.to_owned())
}

impl Roster {
    /// `group[32] | epoch[4] | name | count[1] | (FP[48] | role[1] | name)... | (tag[1] | length[1] | value)...`.
    /// Tag 1 is the letter timer; unknown ones are skipped.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = [&self.group[..], &self.epoch.to_be_bytes()].concat();
        put_name(&mut out, &self.name);
        out.push(self.members.len().min(MAX_MEMBERS) as u8);
        for m in self.members.iter().take(MAX_MEMBERS) {
            out.extend_from_slice(&m.peer[..]);
            out.push(m.leader.into());
            put_name(&mut out, &m.name);
        }
        if self.timer != 0 {
            out.extend([1, 4]);
            out.extend(self.timer.to_be_bytes());
        }
        out
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        let mut r = Reader::new(raw);
        let (group, epoch, name) = (r.array()?, r.u32()?, read_name(&mut r)?);
        let count = usize::from(r.u8()?);
        if !(1..=MAX_MEMBERS).contains(&count) {
            return Err(Error::Limit);
        }
        let mut members: Vec<Entry> = Vec::with_capacity(count);
        for _ in 0..count {
            let peer = Bytes(r.array()?);
            // An unknown role gives no rights.
            let entry = Entry { peer, leader: r.u8()? == 1, name: read_name(&mut r)? };
            // One order for everyone, otherwise equal lists would give different hashes. It also means nobody is there twice.
            if members.last().is_some_and(|last| last.peer >= entry.peer) {
                return Err(Error::Format);
            }
            members.push(entry);
        }
        let mut timer = 0;
        while r.end().is_err() {
            let (tag, len) = (r.u8()?, r.u8()?);
            let value = r.take(len.into())?;
            if let (1, Ok(value)) = (tag, value.try_into()) {
                timer = u32::from_be_bytes(value);
            }
        }
        Ok(Self { group, epoch, name, members, timer })
    }

    pub fn parts(&self) -> Result<Vec<Body>> {
        let part = |part, parts, bytes| Body::Roster { part, parts, bytes };
        split(&self.encode(), PART, part)
    }
}

impl Affair {
    fn encode(&self) -> (u8, Vec<u8>) {
        let mut out = Vec::new();
        match self {
            Self::Invite { seat, name } => {
                out.extend_from_slice(seat);
                put_name(&mut out, name);
                (1, out)
            }
            Self::Accept { seat, name } => {
                out.extend_from_slice(seat);
                put_name(&mut out, name);
                (2, out)
            }
            Self::Leave { seat } => (3, seat.to_vec()),
            Self::Introduce { peer, invite } => (4, [&peer[..], invite].concat()),
        }
    }

    /// `None` is an action from a future version.
    fn read(kind: u8, r: &mut Reader<'_>) -> Result<Option<Self>> {
        Ok(Some(match kind {
            1 => Self::Invite { seat: r.array()?, name: read_name(r)? },
            2 => Self::Accept { seat: r.array()?, name: read_name(r)? },
            3 => Self::Leave { seat: r.array()? },
            4 => Self::Introduce {
                peer: Bytes(r.array()?),
                invite: Zeroizing::new(r.rest().to_vec()),
            },
            _ => return Ok(None),
        }))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Content {
    pub id: MessageId,
    pub time_ms: u64,
    pub body: Body,
}

fn split(raw: &[u8], size: usize, make: impl Fn(u8, u8, Vec<u8>) -> Body) -> Result<Vec<Body>> {
    let chunks: Vec<&[u8]> = raw.chunks(size).collect();
    if chunks.is_empty() {
        return Err(Error::Format);
    }
    if chunks.len() > MAX_PARTS {
        return Err(Error::Limit);
    }
    let parts = u8::try_from(chunks.len()).map_err(|_| Error::Limit)?;
    Ok((0..parts).zip(chunks).map(|(part, c)| make(part, parts, c.to_vec())).collect())
}

/// Splits a text into parts. A long text is an error, not a silent cut. With `group`, a part of a letter to a group is
/// shorter: a header stands before it. Room for the timer and the reply is always left: the number of parts must not depend
/// on whether the letter disappears or what it replies to.
pub fn split_text(text: &str, group: bool) -> Result<Vec<Body>> {
    split(text.as_bytes(), room(group), |part, parts, bytes| Body::Text { part, parts, bytes })
}

/// The same for the lines of a list.
pub fn split_list(lines: &str, group: bool) -> Result<Vec<Body>> {
    split(lines.as_bytes(), room(group), |part, parts, bytes| Body::List { part, parts, bytes })
}

const fn room(group: bool) -> usize {
    PART - FADING_HEAD - REPLY_HEAD - if group { GROUP_HEAD } else { 0 }
}

impl Place {
    /// `number[4] | what is there[1] | service[32] | mailbox[32] | ticket[48]`; what is absent is left out.
    pub fn encode(&self) -> Vec<u8> {
        let has = u8::from(self.service.is_some()) | u8::from(self.mailbox.is_some()) << 1;
        let mut out = self.number.to_be_bytes().to_vec();
        out.push(has);
        out.extend(self.service.iter().flatten());
        out.extend(self.mailbox.iter().flat_map(|m| m.at.iter().chain(&m.ticket[..])));
        out
    }

    pub fn read(r: &mut Reader<'_>) -> Result<Self> {
        let (number, has) = (r.u32()?, r.u8()?);
        if !(1..=3).contains(&has) {
            return Err(Error::Format);
        }
        let service = if has & 1 != 0 { Some(r.array()?) } else { None };
        let mailbox = if has & 2 != 0 {
            Some(MailTo { at: r.array()?, ticket: Zeroizing::new(r.array()?) })
        } else {
            None
        };
        // No pass is like that: by it a request to a person is told from one to a mailbox.
        if mailbox.as_ref().is_some_and(|m| *m.ticket == [0; 48]) {
            return Err(Error::Format);
        }
        Ok(Self { number, service, mailbox })
    }
}

impl Spot {
    pub(crate) fn encode(&self) -> Vec<u8> {
        [self.lat.to_be_bytes(), self.lon.to_be_bytes(), self.accuracy.to_be_bytes()].concat()
    }

    fn read(d: &mut Reader<'_>) -> Result<Self> {
        let (lat, lon) = (d.u32()?.cast_signed(), d.u32()?.cast_signed());
        let spot = Self { lat, lon, accuracy: d.u32()? };
        spot.valid().then_some(spot).ok_or(Error::Format)
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let mut d = Reader::new(bytes);
        let spot = Self::read(&mut d)?;
        d.rest().is_empty().then_some(spot).ok_or(Error::Format)
    }
}

impl Media {
    fn encode(&self) -> Vec<u8> {
        let kind = match self.kind {
            MediaKind::Photo => 1,
            MediaKind::Voice => 2,
            MediaKind::Video => 3,
            MediaKind::Circle => 4,
            MediaKind::File => 5,
            MediaKind::Spot => 6,
            MediaKind::Sticker => 7,
            MediaKind::Set => 8,
        };
        [
            &[if self.once { kind | ONCE } else { kind }][..],
            &self.key[..],
            &self.size.to_be_bytes(),
            &self.hash[..],
            &self.duration_ms.to_be_bytes(),
            &self.width.to_be_bytes(),
            &self.height.to_be_bytes(),
            self.name.as_bytes(),
        ]
        .concat()
    }

    fn read(d: &mut Reader<'_>) -> Result<Self> {
        let kind = d.u8()?;
        let once = kind & ONCE != 0;
        let kind = match kind & !ONCE {
            1 => MediaKind::Photo,
            2 => MediaKind::Voice,
            3 => MediaKind::Video,
            4 => MediaKind::Circle,
            // Only what the program itself shows can be destroyed after it has been seen.
            5 if !once => MediaKind::File,
            // Any other place is a letter of its own.
            6 if once => MediaKind::Spot,
            7 if !once => MediaKind::Sticker,
            8 if !once => MediaKind::Set,
            _ => return Err(Error::Format),
        };
        let mut media = Self {
            kind,
            once,
            key: Zeroizing::new(d.array()?),
            size: d.u32()?,
            hash: Bytes(d.array()?),
            duration_ms: d.u32()?,
            width: d.u16()?,
            height: d.u16()?,
            name: String::new(),
        };
        if kind == MediaKind::Sticker {
            let Self { size, width, height, duration_ms, .. } = media;
            if !msgr_pack::possible(size, width, height, duration_ms) {
                return Err(Error::Format);
            }
        }
        if kind == MediaKind::Set {
            let name = std::str::from_utf8(d.rest()).map_err(|_| Error::Format)?;
            let Self { size, width, height: 0, duration_ms: 0, .. } = media else {
                return Err(Error::Format);
            };
            if !msgr_pack::is_word(name) || !msgr_pack::possible_size(width, size) {
                return Err(Error::Format);
            }
            media.name = name.into();
        }
        if kind == MediaKind::File {
            let name = d.rest();
            if name.len() > crate::files::NAME {
                return Err(Error::Format);
            }
            let name = std::str::from_utf8(name).map_err(|_| Error::Format)?;
            media.name = crate::files::file_name(name);
        }
        Ok(media)
    }
}

impl Body {
    pub(crate) fn encode(&self) -> Result<(u8, Vec<u8>)> {
        Ok(match self {
            Self::Text { part, parts, bytes } => (1, [&[*part, *parts][..], bytes].concat()),
            Self::Received(ids) => (2, ids.concat()),
            Self::Media(m) => (3, m.encode()),
            Self::Story(m) => (STORY, m.encode()),
            Self::Watched(id) => (WATCHED, id.to_vec()),
            Self::Answer { story, reaction, body } => {
                let (kind, data) = body.encode()?;
                let data = Zeroizing::new(data);
                let kind = if *reaction { kind | REACTS } else { kind };
                (ANSWER, [&story[..], &[kind], &data].concat())
            }
            Self::Profile(p) => {
                // Not more than ABOUT characters.
                let len = p.about.len() as u16;
                let mut out = [p.number.to_be_bytes(), p.since.to_be_bytes()].concat();
                out.extend(len.to_be_bytes());
                out.extend(p.about.as_bytes());
                put_name(&mut out, &p.name);
                if let Some(photo) = &p.photo {
                    out.extend_from_slice(&Zeroizing::new(photo.encode()));
                }
                (PROFILE, out)
            }
            Self::Place(place) => (PLACE, place.encode()),
            Self::Queue { number, secret } => {
                (QUEUE, [&number.to_be_bytes()[..], &secret[..]].concat())
            }
            Self::Roster { part, parts, bytes } => (ROSTER, [&[*part, *parts][..], bytes].concat()),
            Self::Group { group, epoch, list, body } => {
                let (kind, data) = body.encode()?;
                let data = Zeroizing::new(data);
                (GROUP, [&group[..], &epoch.to_be_bytes(), &list[..], &[kind], &data].concat())
            }
            Self::Affair(group, affair) => {
                let (kind, data) = affair.encode();
                let data = Zeroizing::new(data);
                (AFFAIR, [&[kind][..], group, &data].concat())
            }
            Self::Fading { seconds, body } => {
                let (kind, data) = body.encode()?;
                let data = Zeroizing::new(data);
                (FADING, [&seconds.to_be_bytes()[..], &[kind], &data].concat())
            }
            Self::Reply { to, body } => {
                let (kind, data) = body.encode()?;
                let data = Zeroizing::new(data);
                (REPLY, [&to[..], &[kind], &data].concat())
            }
            Self::Timer { number, seconds } => {
                (TIMER, [number.to_be_bytes(), seconds.to_be_bytes()].concat())
            }
            Self::Enough(id) => (ENOUGH, id.to_vec()),
            Self::Spot(spot) => (SPOT, spot.encode()),
            Self::Met(Glimpse { slot, tag }) => (MET, [&slot.to_be_bytes()[..], tag].concat()),
            Self::Reaction { to, emoji } => (REACTION, [&to[..], emoji.as_bytes()].concat()),
            Self::List { part, parts, bytes } => (LIST, [&[*part, *parts][..], bytes].concat()),
            Self::Ticks { to, marks } => (TICKS, [&to[..], &marks.to_be_bytes()].concat()),
            Self::Pin { to, on } => (PIN, [&to[..], &[u8::from(*on)]].concat()),
            Self::Sticker(Sticker { set, number, emoji }) => {
                (STICKER, [&[*set, *number][..], emoji.as_bytes()].concat())
            }
            Self::Unknown => return Err(Error::Format),
        })
    }

    pub(crate) fn read(kind: u8, id: &MessageId, d: &mut Reader<'_>) -> Result<Self> {
        let body = match kind {
            1 | LIST | ROSTER => {
                let (part, parts) = (d.u8()?, d.u8()?);
                let bytes = d.rest().to_vec();
                if part >= parts
                    || usize::from(parts) > MAX_PARTS
                    || bytes.is_empty()
                    || id.last() != Some(&part)
                {
                    return Err(Error::Format);
                }
                match kind {
                    ROSTER => Self::Roster { part, parts, bytes },
                    LIST => Self::List { part, parts, bytes },
                    _ => Self::Text { part, parts, bytes },
                }
            }
            2 => {
                let (ids, tail) = d.rest().as_chunks::<16>();
                if ids.is_empty() || !tail.is_empty() {
                    return Err(Error::Format);
                }
                Self::Received(ids.to_vec())
            }
            3 => Self::Media(Media::read(d)?),
            PLACE => Self::Place(Place::read(d)?),
            QUEUE => Self::Queue { number: d.u32()?, secret: Zeroizing::new(d.array()?) },
            GROUP => {
                let (group, epoch, list) = (d.array()?, d.u32()?, Bytes(d.array()?));
                let body = match d.u8()? {
                    // The rest concerns the two of them.
                    kind @ (1 | 3 | SPOT | LIST | STICKER | FADING | REACTION | TICKS | PIN
                    | REPLY) => Box::new(Self::read(kind, id, d)?),
                    _ => return Ok(Self::Unknown),
                };
                Self::Group { group, epoch, list, body }
            }
            AFFAIR => {
                let (kind, group) = (d.u8()?, d.array()?);
                let Some(affair) = Affair::read(kind, d)? else { return Ok(Self::Unknown) };
                Self::Affair(group, affair)
            }
            FADING => {
                let seconds = d.u32()?;
                let body = match d.u8()? {
                    kind @ (1 | 3 | SPOT | LIST | STICKER | REPLY | ANSWER) => {
                        Box::new(Self::read(kind, id, d)?)
                    }
                    _ => return Ok(Self::Unknown),
                };
                if seconds == 0 {
                    return Err(Error::Format);
                }
                Self::Fading { seconds, body }
            }
            REPLY => {
                let to = d.array()?;
                let body = match d.u8()? {
                    kind @ (1 | 3 | SPOT | LIST | STICKER) => Box::new(Self::read(kind, id, d)?),
                    _ => return Ok(Self::Unknown),
                };
                Self::Reply { to, body }
            }
            STORY => match Media::read(d)? {
                Media { once: true, .. } => return Err(Error::Format),
                m if matches!(m.kind, MediaKind::Photo | MediaKind::Video | MediaKind::Circle) => {
                    Self::Story(m)
                }
                _ => return Err(Error::Format),
            },
            WATCHED => Self::Watched(d.array()?),
            ANSWER => {
                let story = d.array()?;
                let kind = d.u8()?;
                let body = match kind & !REACTS {
                    1 => Box::new(Self::read(1, id, d)?),
                    _ => return Ok(Self::Unknown),
                };
                Self::Answer { story, reaction: kind & REACTS != 0, body }
            }
            PROFILE => {
                let (number, since, len) = (d.u32()?, d.u32()?, d.u16()?);
                let about = std::str::from_utf8(d.take(len.into())?).map_err(|_| Error::Format)?;
                let about = clean_about(about);
                let len = d.u8()?;
                let name = std::str::from_utf8(d.take(len.into())?).map_err(|_| Error::Format)?;
                let name = clean_own_name(name);
                let photo = if d.end().is_ok() { None } else { Some(Media::read(d)?) };
                if photo.as_ref().is_some_and(|m| m.once || m.kind != MediaKind::Photo) {
                    return Err(Error::Format);
                }
                Self::Profile(Profile { number, since, about, name, photo })
            }
            ENOUGH => Self::Enough(d.array()?),
            SPOT => Self::Spot(Spot::read(d)?),
            MET => Self::Met(Glimpse { slot: d.u32()?, tag: d.array()? }),
            TIMER => Self::Timer { number: d.u32()?, seconds: d.u32()? },
            TICKS => Self::Ticks { to: d.array()?, marks: d.u32()? },
            PIN => {
                let to = d.array()?;
                let on = match d.u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(Error::Format),
                };
                Self::Pin { to, on }
            }
            STICKER => {
                let (set, number) = (d.u8()?, d.u8()?);
                let emoji = std::str::from_utf8(d.rest()).map_err(|_| Error::Format)?.to_owned();
                if !is_emoji(&emoji) {
                    return Err(Error::Format);
                }
                Self::Sticker(Sticker { set, number, emoji })
            }
            REACTION => {
                let to = d.array()?;
                let emoji = std::str::from_utf8(d.rest()).map_err(|_| Error::Format)?.to_owned();
                if !emoji.is_empty() && !is_emoji(&emoji) {
                    return Err(Error::Format);
                }
                Self::Reaction { to, emoji }
            }
            _ => return Ok(Self::Unknown),
        };
        // A newer kind inside a known one: nobody has read it to the end, and the whole is as unknown as it is.
        if let Self::Group { body, .. }
        | Self::Fading { body, .. }
        | Self::Reply { body, .. }
        | Self::Answer { body, .. } = &body
            && matches!(**body, Self::Unknown)
        {
            return Ok(Self::Unknown);
        }
        d.end()?;
        Ok(body)
    }
}

impl Content {
    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        let (kind, data) = self.body.encode()?;
        let data = Zeroizing::new(data);
        if data.len() > BODY {
            return Err(Error::Limit);
        }
        let len = u16::try_from(data.len()).map_err(|_| Error::Limit)?;
        let mut out = Vec::with_capacity(CONTENT);
        out.push(kind);
        out.extend_from_slice(&self.id);
        out.extend_from_slice(&self.time_ms.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&data);
        Ok(Zeroizing::new(pad(out, CONTENT)?))
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        if raw.len() != CONTENT {
            return Err(Error::Format);
        }
        let mut r = Reader::new(raw);
        let kind = r.u8()?;
        let id: MessageId = r.array()?;
        let time_ms = r.u64()?;
        let len = r.u16()?;
        let body = Body::read(kind, &id, &mut Reader::new(r.take(len.into())?))?;
        Ok(Self { id, time_ms, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let media = Media {
            kind: MediaKind::Voice,
            once: true,
            key: Zeroizing::new([1; 32]),
            size: 7,
            hash: Bytes([2; 48]),
            duration_ms: 3,
            width: 4,
            height: 5,
            name: String::new(),
        };
        let mut bodies = split_text(&"привет ".repeat(300), false).unwrap();
        let photo = Media { kind: MediaKind::Photo, once: false, ..media.clone() };
        for photo in [None, Some(photo.clone())] {
            let about = "я".repeat(ABOUT);
            let name = "😀".repeat(if photo.is_some() { OWN_NAME } else { 0 });
            bodies.push(Body::Profile(Profile { number: 1, since: 2, about, name, photo }));
        }
        for reaction in [false, true] {
            let body = Box::new(Body::Text { part: 9, parts: 10, bytes: vec![1] });
            bodies.push(Body::Answer { story: [8; 16], reaction, body });
        }
        bodies.extend([Body::Story(photo), Body::Watched([8; 16])]);
        let set = |name: &str, size, width, height| {
            let (kind, once, name) = (MediaKind::Set, false, name.into());
            Body::Media(Media {
                kind,
                once,
                name,
                size,
                width,
                height,
                duration_ms: 0,
                ..media.clone()
            })
        };
        bodies.push(set("Black cat", 8192 + 3 * 65536, 2, 0));
        for (name, size, width, height) in [
            ("Black  cat", 8192 + 3 * 65536, 2, 0),
            ("", 8192 + 3 * 65536, 2, 0),
            ("Black cat", 8193 + 3 * 65536, 2, 0),
            ("Black cat", 8192 + 9 * 65536, 2, 0),
            ("Black cat", 8192 + 40 * 65536, 31, 0),
            ("Black cat", 8192 + 3 * 65536, 2, 1),
        ] {
            let (time_ms, body) = (1, set(name, size, width, height));
            let c = Content { id: [9; 16], time_ms, body }.encode().unwrap();
            assert!(Content::decode(&c).is_err(), "{name} {size} {width} {height}");
        }
        bodies.extend([Body::Received(vec![[7; 16]; MAX_ACKS]), Body::Media(media)]);
        bodies.push(Body::Met(Glimpse { slot: 6, tag: [7; 16] }));
        bodies.extend(split_list("дела\nхлеб\nвода", true).unwrap());
        bodies.push(Body::Ticks { to: [8; 16], marks: 1 << 31 | 1 });
        bodies.push(Body::Sticker(Sticker { set: 9, number: 255, emoji: "👋🏿".into() }));
        bodies.push(Body::Queue { number: 5, secret: Zeroizing::new([3; 32]) });
        let mailbox = Some(MailTo { at: [5; 32], ticket: Zeroizing::new([6; 48]) });
        for (service, mailbox) in
            [(Some([4; 32]), None), (None, mailbox.clone()), (Some([4; 32]), mailbox)]
        {
            bodies.push(Body::Place(Place { number: 7, service, mailbox }));
        }
        for body in bodies {
            let mut id = [9; 16];
            if let Body::Text { part, .. } | Body::List { part, .. } = body {
                id[15] = part;
            }
            let c = Content { id, time_ms: 1, body };
            assert!(Content::decode(&c.encode().unwrap()).unwrap() == c);
        }
    }

    #[test]
    fn a_description_is_one_plain_line() {
        for (raw, clean) in [
            ("  Привет,\n\t мир \u{202e}!\r\n", "Привет, мир !"),
            ("a\u{200b}\u{0}b", "ab"),
            ("\u{2800} \u{3164}\u{fe0f}", ""),
            ("e\u{301}\u{302}\u{303}\u{200b}\u{304}x\u{301}", "\u{e9}\u{302}\u{303}x\u{301}"),
            ("\u{391}\u{314}\u{301}\u{345}\u{3b4}", "\u{1f8d}\u{3b4}"),
            ("<b>*смело*</b>", "<b>*смело*</b>"),
            ("x\u{301}\u{302}\u{20dd}\u{5b0}", "x\u{5b0}\u{301}"),
        ] {
            assert_eq!(clean_about(raw), clean);
            assert_eq!(clean_about(clean), clean, "the other side changes nothing");
        }
        let long = clean_about(&format!("{} б", "а".repeat(63)));
        assert_eq!(long, "а".repeat(63), "the cut leaves no blank at the end");
        assert_eq!(clean_about(&"😀".repeat(100)).chars().count(), ABOUT);
        // Whoever sends another one shows the same.
        let name = " Анна\n\u{202e}Мария Константиновна".into();
        let sent = Profile { number: 1, since: 2, about: "a\nb".into(), name, photo: None };
        let raw = Content { id: [0; 16], time_ms: 1, body: Body::Profile(sent) }.encode().unwrap();
        let Body::Profile(p) = Content::decode(&raw).unwrap().body else { panic!() };
        assert_eq!((p.about.as_str(), p.name.as_str()), ("a b", "Анна Мария Конст"));
    }

    #[test]
    fn group_formats() {
        let entry = |n: u8| Entry { peer: Bytes([n; 48]), leader: n == 1, name: "я".repeat(64) };
        let list = Roster {
            group: [1; 32],
            epoch: 7,
            name: "Поход".into(),
            members: (0..MAX_MEMBERS as u8).map(entry).collect(),
            timer: 0,
        };
        let fading = Roster { timer: 3600, ..list.clone() };
        assert_eq!(Roster::decode(&fading.encode()).unwrap(), fading);
        // An unknown tag does not get in the way of the timer.
        let raw = [&list.encode()[..], &[9, 2, 0, 0, 1, 4, 0, 0, 14, 16]].concat();
        assert_eq!(Roster::decode(&raw).unwrap(), fading);
        let (raw, parts) = (list.encode(), list.parts().unwrap());
        assert_eq!(Roster::decode(&raw).unwrap(), list);
        assert!(Roster::decode(&[&raw[..], &[9, 2, 0]].concat()).is_err(), "a torn record");
        assert!(Roster::decode(&raw[..raw.len() - 1]).is_err());
        let mut twice = list.clone();
        twice.members[1] = twice.members[0].clone();
        assert!(Roster::decode(&twice.encode()).is_err(), "one member twice");
        let mut odd = list.clone();
        odd.members[3].name = "Анна\u{202e}".into();
        assert!(Roster::decode(&odd.encode()).is_err(), "a name with an invisible character");
        odd.members.clear();
        assert!(Roster::decode(&odd.encode()).is_err(), "empty list");

        let wrap = |body| Body::Group {
            group: [1; 32],
            epoch: 7,
            list: Bytes([2; 48]),
            body: Box::new(body),
        };
        let (seat, name) = ([5; 16], "Анна".to_owned());
        let affairs = [
            Affair::Invite { seat, name: name.clone() },
            Affair::Accept { seat, name },
            Affair::Leave { seat },
            Affair::Introduce { peer: Bytes([3; 48]), invite: Zeroizing::new(vec![4; 200]) },
        ];
        let text = split_text(&"привет ".repeat(300), true).unwrap().into_iter().map(wrap);
        let all = parts.into_iter().chain(text).chain(affairs.map(|a| Body::Affair([1; 32], a)));
        for (n, body) in all.enumerate() {
            let mut id = [9; 16];
            id[15] = match &body {
                Body::Roster { part, .. } => *part,
                Body::Group { body, .. } => match **body {
                    Body::Text { part, .. } => part,
                    _ => 9,
                },
                _ => 9,
            };
            let c = Content { id, time_ms: 1, body };
            assert!(Content::decode(&c.encode().unwrap()).unwrap() == c, "{n}");
        }
        // Inside a group there are only texts and attachments, the rest and the unknown we silently skip.
        for body in [Body::Received(vec![[1; 16]]), wrap(Body::Received(vec![[1; 16]]))] {
            let raw = Content { id: [0; 16], time_ms: 1, body: wrap(body) }.encode().unwrap();
            assert!(Content::decode(&raw).unwrap().body == Body::Unknown);
        }
        let leave = Body::Affair([1; 32], Affair::Leave { seat });
        let mut raw = Content { id: [0; 16], time_ms: 1, body: leave }.encode().unwrap();
        raw[27] = 200;
        assert!(Content::decode(&raw).unwrap().body == Body::Unknown);
    }

    #[test]
    fn limits() {
        let size = PART - FADING_HEAD - REPLY_HEAD;
        for (group, size) in [(false, size), (true, size - GROUP_HEAD)] {
            let longest = "a".repeat(size * MAX_PARTS);
            // Even the longest letter can be a reply and disappear, in a group too.
            for body in split_text(&longest, group).unwrap() {
                let mut id = [0; 16];
                if let Body::Text { part, .. } = body {
                    id[15] = part;
                }
                let reply = Body::Reply { to: [0; 16], body: Box::new(body) };
                let mut body = Body::Fading { seconds: 60, body: Box::new(reply) };
                if group {
                    let list = Bytes([0; 48]);
                    body = Body::Group { group: [1; 32], epoch: 1, list, body: Box::new(body) };
                }
                let c = Content { id, time_ms: 1, body };
                assert!(Content::decode(&c.encode().unwrap()).unwrap() == c);
            }
            assert!(split_text(&(longest + "a"), group).is_err());
        }
        assert!(split_text("", false).is_err());
        assert!(Content::decode(&[0; CONTENT - 1]).is_err());
        let mut raw = vec![0; CONTENT];
        (raw[0], raw[25], raw[26]) = (1, 0xff, 0xff);
        assert!(Content::decode(&raw).is_err(), "length bigger than the content");
        let mut raw = vec![0; CONTENT];
        (raw[0], raw[26]) = (PLACE, 5);
        assert!(Content::decode(&raw).is_err(), "not a single address");
        (raw[0], raw[26]) = (4, 1);
        assert!(Content::decode(&raw).unwrap().body == Body::Unknown);
        (raw[0], raw[26], raw[27]) = (3, 93, 6);
        assert!(Content::decode(&raw).is_err(), "a place as a file is only for one viewing");
        raw[27] |= ONCE;
        assert!(
            matches!(Content::decode(&raw).unwrap().body, Body::Media(m) if m.kind == MediaKind::Spot)
        );
        for (lat, lon) in [(900_000_001, 0), (0, i32::MIN)] {
            let body = Body::Spot(Spot { lat, lon, accuracy: 1 });
            let raw = Content { id: [0; 16], time_ms: 1, body }.encode().unwrap();
            assert!(Content::decode(&raw).is_err(), "no such place on Earth");
        }
        let body = Body::Reply { to: [1; 16], body: Box::new(Body::Received(vec![[1; 16]])) };
        let raw = Content { id: [0; 16], time_ms: 1, body }.encode().unwrap();
        assert!(Content::decode(&raw).unwrap().body == Body::Unknown, "a reply that is no letter");
        // A newer kind of letter with something in it, as deep as it may stand.
        let text = || Box::new(Body::Text { part: 0, parts: 1, bytes: vec![7; 9] });
        let reply = || Box::new(Body::Reply { to: [1; 16], body: text() });
        let fading = |body| Box::new(Body::Fading { seconds: 60, body });
        let answer = Box::new(Body::Answer { story: [1; 16], reaction: false, body: text() });
        let group = |body| Body::Group { group: [1; 32], epoch: 1, list: Bytes([0; 48]), body };
        for body in [*fading(reply()), *fading(answer), group(reply()), group(fading(reply()))] {
            let mut raw = Content { id: [0; 16], time_ms: 1, body }.encode().unwrap();
            // The kind stands before the number of the part and the number of parts.
            let text = raw.windows(3).position(|w| w == [1, 0, 1]).unwrap();
            raw[text] = 30;
            assert!(Content::decode(&raw).unwrap().body == Body::Unknown);
        }
        let body = Body::Text { part: 1, parts: 2, bytes: vec![1] };
        let raw = Content { id: [0; 16], time_ms: 1, body }.encode().unwrap();
        assert!(Content::decode(&raw).is_err(), "id is not from this part");
    }
}
