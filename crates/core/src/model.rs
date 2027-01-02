//! Records of the local database. A record key is the kind letter and big-endian numbers, so that the order is right.

use std::ops::RangeInclusive;

use msgr_net::crypto::{Bytes, Digest, Key, expand};
use msgr_net::net::Onion;
use msgr_net::pass::terms;
use msgr_net::store::{Born, ChunkId, Pass, Ticket};
use msgr_net::tor::Rules;
use msgr_translate::Listed;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::channels::WINDOW;
use crate::content::{Entry, GroupId, MAX_POINTS, Media, MediaKind, MessageId, Seat, clean_point};
use crate::db::{DbError, Name, Tx};
use crate::echoes::Once;
use crate::envelope::{Assembly, Queue};
use crate::handshake::{Pending, Prekey};
use crate::identity::Fingerprint;
use crate::invite::Invite;
use crate::ratchet::Ratchet;
use crate::styled::{Link, Styled, links};

pub const SETTINGS: &[u8] = b"s";
/// Read only by `Db::root`: whatever else goes through memory must not bring the seed along.
pub const SEED: &[u8] = b"#s";
pub const SHARE: &[u8] = b"g";
/// Tor entry relays.
pub const ENTRIES: &[u8] = b"#e";
/// One counter for contacts, groups and channels: two of them never share a chat number.
pub const CONTACT_COUNTER: &[u8] = b"#c";
/// One counter for messages, outgoing items and attachments: it also sets the order.
pub const COUNTER: &[u8] = b"#m";
/// How many bytes of others' records we hold.
pub const LETTERS_SIZE: &[u8] = b"#f";
pub const CHUNKS_SIZE: &[u8] = b"#g";
/// What we say about ourselves, and who is shown our stories.
pub const CARD: &[u8] = b"#p";
pub const AUDIENCE: &[u8] = b"#a";
/// The keys of those of whom nothing is shown.
pub const BLOCKED: &[u8] = b"#x";
/// Which start of each of our mailboxes we know: `Vec<(Onion, Born)>`.
pub const BORN: &[u8] = b"#b";

/// So many receipts wait for one contact.
const MAX_OWED: usize = 4096;

macro_rules! keys {
    ($($name:ident($($arg:ident: $t:ty),*) = $tag:literal;)*) => {
        $(pub fn $name($($arg: $t),*) -> Vec<u8> {
            [vec![$tag], $(KeyPart::bytes(&$arg)),*].concat()
        })*
        #[cfg(test)]
        const TAGS: &[u8] = &[$($tag),*];
    };
}

trait KeyPart {
    fn bytes(&self) -> Vec<u8>;
}

impl KeyPart for u8 {
    fn bytes(&self) -> Vec<u8> {
        vec![*self]
    }
}
impl KeyPart for u16 {
    fn bytes(&self) -> Vec<u8> {
        self.to_be_bytes().to_vec()
    }
}
impl KeyPart for u32 {
    fn bytes(&self) -> Vec<u8> {
        self.to_be_bytes().to_vec()
    }
}
impl KeyPart for u64 {
    fn bytes(&self) -> Vec<u8> {
        self.to_be_bytes().to_vec()
    }
}
impl KeyPart for &Name {
    fn bytes(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}
/// For a beginning made of the parts above and for the name of a way between languages: neither a person nor a letter
/// goes here as it is.
impl KeyPart for &[u8] {
    fn bytes(&self) -> Vec<u8> {
        self.to_vec()
    }
}

keys! {
    contacts() = b'c';
    contact(id: u32) = b'c';
    groups() = b'r';
    group(id: u32) = b'r';
    all_messages() = b'm';
    messages(chat: u32) = b'm';
    message(chat: u32, seq: u64) = b'm';
    later_all() = b'l';
    later_to(peer: &Name) = b'l';
    later(peer: &Name, seq: u64) = b'l';
    held_all() = b'q';
    held(contact: u32) = b'q';
    held_one(contact: u32, id: &Name) = b'q';
    outbox() = b'o';
    out_item(seq: u64) = b'o';
    seen(who: &[u8], id: &Name) = b'i';
    seen_by(who: &[u8]) = b'i';
    seen_all() = b'i';
    partial(who: &[u8], id: &Name) = b'p';
    partials(who: &[u8]) = b'p';
    partials_all() = b'p';
    blobs() = b'b';
    blob(id: u64) = b'b';
    pieces(id: u64) = b'a';
    piece(id: u64, index: u16) = b'a';
    uploads() = b'u';
    upload(id: u64) = b'u';
    downloads() = b'd';
    download(id: u64) = b'd';
    chunk(id: u64, index: u16) = b'k';
    foreign_all() = b'f';
    foreign_part(part: u8) = b'f';
    foreign(part: u8, seq: u64) = b'f';
    known_all() = b'h';
    known(hash: &Name) = b'h';
    drafts() = b'D';
    draft(chat: u32) = b'D';
    channels() = b't';
    channel(id: u32) = b't';
    pages(channel: u32) = b'x';
    page(channel: u32, index: u32) = b'x';
    joined_all() = b'j';
    joined(secret: &Name) = b'j';
    timer(chat: u32) = b'v';
    fading_all() = b'y';
    fading_in(chat: u32) = b'y';
    fading(chat: u32, seq: u64) = b'y';
    named_in(chat: u32) = b'n';
    named(chat: u32, id: &Name) = b'n';
    reactions_all() = b'e';
    reactions_in(chat: u32) = b'e';
    reactions(chat: u32, id: &Name) = b'e';
    corners() = b'z';
    corner(chat: u32) = b'z';
    unasked(chat: u32) = b'U';
    unread_in(chat: u32) = b'W';
    unread(chat: u32, seq: u64) = b'W';
    stories() = b'S';
    story(seq: u64) = b'S';
    leaving_all() = b'V';
    leaving(seq: u64) = b'V';
    tales_all() = b'T';
    tales(contact: u32) = b'T';
    tale(contact: u32, id: &Name) = b'T';
    lists() = b'L';
    list(id: u32) = b'L';
    sets() = b'K';
    set(id: u64) = b'K';
    mine() = b'M';
    my(id: u64) = b'M';
    tongues() = b'N';
    tongue(way: &Name) = b'N';
    echoes(channel: u32) = b'E';
    echo(channel: u32, post: u32) = b'E';
}

/// Bytes of files: these records have no structure of their own.
pub(crate) fn is_raw(key: &[u8]) -> bool {
    matches!(key.first(), Some(b'a' | b'k'))
}

/// A finished piece of a file, which takes room until its file is deleted.
pub(crate) fn is_piece(key: &[u8]) -> bool {
    key.first() == Some(&b'a')
}

/// Whose letters these are: of a contact or a channel, or of a member of the group `chat`.
pub(crate) fn who(chat: u32, member: Option<&Name>) -> Vec<u8> {
    [&chat.to_be_bytes()[..], member.map_or(&[], |n| &n.0[..])].concat()
}

/// The name of the letter at the end of a key.
pub(crate) fn name_of(key: &[u8]) -> Name {
    Name(key.last_chunk().copied().unwrap_or_default())
}

/// The last 8 bytes of a record key are its number.
pub fn seq_of(key: &[u8]) -> u64 {
    key.last_chunk().map_or(0, |b| u64::from_be_bytes(*b))
}

/// The owner's mailbox and the right to read it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    pub at: Onion,
    #[serde(with = "secret")]
    pub pass: Zeroizing<Pass>,
}

/// serde itself handles arrays only up to 32 bytes.
mod secret {
    use super::{Bytes, Deserialize, Serialize, Zeroizing};

    pub fn serialize<S: serde::Serializer>(
        v: &Zeroizing<[u8; 48]>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        Bytes(**v).serialize(s)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Zeroizing<[u8; 48]>, D::Error> {
        Ok(Zeroizing::new(Bytes::deserialize(d)?.0))
    }
}

/// Where to look for us. Contacts learn this from a `Place` letter.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Grows: a late letter will not bring back the previous address.
    pub number: u32,
    pub service: Option<Onion>,
    pub mailbox: Option<MailTo>,
}

/// The other side's mailbox and the ticket with which one writes to them there.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailTo {
    pub at: Onion,
    #[serde(with = "secret")]
    pub ticket: Zeroizing<Ticket>,
}

/// The numbers of our addresses. Their keys are derived from the seed and are not in the database.
#[derive(Clone, Serialize, Deserialize)]
pub struct Addresses {
    /// Random for every database: an identity restored on another device will not take this address.
    pub device: [u8; 16],
    pub main: u32,
    /// The day of the last move.
    pub moved: u32,
    /// Former addresses and the last day each of them works.
    pub old: Vec<(u32, u32)>,
    /// The address for invitations: the main one is not shown in links.
    pub door: Option<u32>,
    /// Former invitation addresses and their last days: removed contacts know them.
    pub shut: Vec<(u32, u32)>,
    pub next: u32,
    /// The number of the current `Place`.
    pub number: u32,
}

/// A mailbox we have left.
#[derive(Clone, Serialize, Deserialize)]
pub struct Former {
    pub mailbox: Mailbox,
    /// The day on which we stop looking there.
    pub until: u32,
    pub named: Named,
}

impl Former {
    /// Whether our place with this number named it.
    pub(crate) fn knew(&self, number: u32) -> bool {
        self.named.iter().any(|(since, last)| (*since..=*last).contains(&number))
    }

    /// Nothing comes there any more: we were to stop looking, or the box itself does not let us in.
    pub(crate) fn over(&self, today: u32) -> bool {
        self.until <= today || terms(&self.mailbox.pass).is_ok_and(|terms| terms.until < today)
    }
}

/// From which to which number our `Place` named a mailbox. More than one such time if we came back to it.
pub type Named = Vec<(u32, u32)>;

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub addresses: Addresses,
    pub mailbox: Option<Mailbox>,
    /// Since which number of our `Place` it has been the present one, and when it was before.
    pub since: u32,
    pub named: Named,
    /// The mailboxes before it: whoever has not heard of the present one writes there, and looks there.
    pub former: Vec<Former>,
    /// Numbers of removed contacts: they still have tickets, but the mailbox will accept nothing from them.
    pub blocked: Vec<u64>,
    /// Run our own service. Without it letters wait only in the mailbox.
    pub direct: bool,
    /// Exchange with devices nearby.
    pub offline: bool,
    pub rules: Rules,
    /// The language into which letters are translated.
    pub tongue: Option<String>,
}

impl Settings {
    pub fn new(rules: Rules) -> crate::Result<Self> {
        Ok(Self {
            addresses: Addresses::new()?,
            mailbox: None,
            since: 0,
            named: Vec::new(),
            former: Vec::new(),
            blocked: Vec::new(),
            direct: true,
            offline: false,
            rules,
            tongue: None,
        })
    }
}

/// Whether people nearby may send and receive their own through our internet, and how much has gone in a day.
/// Not in `Settings`: the usage is written often.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct Share {
    pub on: bool,
    pub day: u32,
    pub bytes: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Inbox {
    pub queue: Queue,
    pub created: u32,
    /// The day the other side moved to the new queue: we wait for late arrivals and forget it.
    pub retired: Option<u32>,
}

impl Inbox {
    pub fn new(queue: Queue, day: u32) -> Self {
        Self { queue, created: day, retired: None }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Stage {
    /// We invited. `answered` is the hash of the accepted step 2: a different response will not do any more.
    Invited {
        secret: Key,
        prekey: Prekey,
        answered: Option<Digest>,
    },
    /// We were invited.
    Joining {
        secret: Key,
        inviter: Fingerprint,
        pending: Option<Pending>,
    },
    Active,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Contact {
    pub id: u32,
    pub name: String,
    pub created_day: u32,
    pub peer: Option<Fingerprint>,
    pub verified: bool,
    pub stage: Stage,
    pub send: Option<Queue>,
    /// The current queue is the last one.
    pub recv: Vec<Inbox>,
    pub ratchet: Option<Ratchet>,
    /// When the session was made, or the acquaintance begun if there is none yet, counted in order: of two contacts with one
    /// person the latest is surely theirs.
    pub made: u64,
    pub assembly: Assembly,
    /// Accepted messages that have not been reported yet.
    pub acks: Vec<MessageId>,
    pub unread: u32,
    /// The number of our last new queue and of the last one the other side asked about.
    pub queue_number: u32,
    pub peer_queue_number: u32,
    /// Where to look for the other side. For an invitee before the two are acquainted, the address from the link.
    pub place: Place,
    /// The number of our `Place` whose receipt they confirmed.
    pub told: u32,
    /// The number our `Place` had when they last learned of it, from the link or from a letter: by it we know into which
    /// of our mailboxes they look.
    pub knows: Option<u32>,
    /// Came by our link and so far knows only its address.
    pub by_door: bool,
    /// The number of the address in that link. None: it names only our mailbox.
    pub door: Option<u32>,
    /// Under this number they write into our mailbox.
    pub writer: u64,
    /// The last day when something came from them without the internet.
    pub near_day: u32,
    /// Needed only by groups: not in the contact list.
    pub hidden: bool,
    /// The group whose leader has introduced them. Not its name: the group may be hidden by now.
    pub via: Option<u32>,
    /// §14: the pair's shared key in case one of the sides is restored from a backup. It does not change: otherwise a second
    /// attempt with the same backup would not succeed.
    pub renew: Option<Key>,
    /// It is we who were restored and are waiting for the other side to answer.
    pub restored: bool,
    /// The secret of the link by which they came, if they may still be waiting for our third step: we came back from a
    /// copy made before they had it. Without it they cannot answer our knock.
    pub link: Option<Key>,
    /// It is they who were restored, and the new session is not ready yet.
    pub again: Vec<Again>,
    pub called: Option<Called>,
    /// What they say about themselves, and the last number of ours that they have confirmed.
    pub card: Card,
    pub carded: u32,
    /// We have written to them in person, even if those letters are deleted by now.
    pub written: bool,
    /// Deleted, but kept for a group or until they learn that we have left theirs.
    pub dropped: bool,
}

/// What a person says about themselves: ours, or that of a contact.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Card {
    /// Zero: they have said nothing.
    pub number: u32,
    pub about: String,
    /// What they call themselves. The one we show them under is `Contact::name`.
    pub name: String,
    pub photo: Option<Face>,
    /// The next photo while it is on its way: until then the former one is shown.
    pub coming: Option<Face>,
    /// When they said it, by their clock.
    pub said_ms: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Face {
    pub blob: u64,
    /// Seconds: when it was set.
    pub since: u32,
}

/// A story of ours.
#[derive(Clone, Serialize, Deserialize)]
pub struct Story {
    /// Its file on the way to our mailbox. No contact, and `left` is what is not there yet.
    pub file: Upload,
    pub id: MessageId,
    pub time_ms: u64,
    /// Who gets it: those who were chosen when it was published.
    pub to: Vec<u32>,
    /// Because of which numbers they were chosen: see `audience::shown`.
    pub why: Vec<u32>,
    /// Who has seen it and when.
    pub seen: Vec<(u32, u64)>,
    /// They have been told about it.
    pub told: bool,
    /// The mailboxes where it may lie, the present one last, and which start of that one it was.
    pub lies: Vec<Mailbox>,
    pub born: Born,
}

/// A story that is over and may still lie in this mailbox: only what it takes to have it out of there.
#[derive(Clone, Serialize, Deserialize)]
pub struct Leaving {
    pub mailbox: Mailbox,
    pub name: ChunkId,
    /// By then the mailbox has forgotten it by itself.
    pub until_ms: u64,
    pub next_ms: u64,
    pub tries: u32,
}

/// A story of a contact.
#[derive(Clone, Serialize, Deserialize)]
pub struct Tale {
    pub contact: u32,
    pub id: MessageId,
    pub time_ms: u64,
    /// The time the author has given it: by that the parts of one film stand in order.
    pub made_ms: u64,
    pub kind: Kind,
    pub key: Key,
    pub size: u32,
    pub hash: Digest,
    /// The mark that its letter has come.
    pub mark: Vec<u8>,
    /// Its file here: nothing is loaded until the person opens it.
    pub blob: Option<u64>,
    pub seen: bool,
}

/// Contacts under a common name. Only we know of it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct List {
    pub id: u32,
    pub name: String,
    pub people: Vec<u32>,
}

/// Who is shown our stories.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Audience {
    /// Everybody but those named here, or nobody but them.
    pub all: bool,
    pub people: Vec<u32>,
    pub lists: Vec<u32>,
    /// Hidden ones who are named when `all` is the other way round. The screen cannot carry them over as it does the rest.
    pub(crate) aside: Vec<u32>,
}

impl Default for Audience {
    fn default() -> Self {
        Self { all: true, people: Vec::new(), lists: Vec::new(), aside: Vec::new() }
    }
}

/// Our invitation for a member of a common group.
#[derive(Clone, Serialize, Deserialize)]
pub struct Called {
    pub invite: Zeroizing<Vec<u8>>,
    /// Those who have been asked to pass it on.
    pub leaders: Vec<u32>,
}

/// A handshake with a restored contact. The old session works until it ends.
#[derive(Clone, Serialize, Deserialize)]
pub struct Again {
    pub seen: Digest,
    /// When they knocked, by their clock.
    pub begun: u32,
    /// `None` means finished; we remember it so as not to answer a repeat.
    pub pending: Option<Pending>,
}

impl Contact {
    /// We are to tell them that `id` has come.
    pub(crate) fn owe(&mut self, id: MessageId) {
        if !self.acks.contains(&id) {
            self.acks.push(id);
        }
        // The oldest letters will come again, and then we will tell again.
        let extra = self.acks.len().saturating_sub(MAX_OWED);
        self.acks.drain(..extra);
    }

    /// The secret of the handshake that `who` starts after being restored. Each side has its own: both may be restored.
    pub(crate) fn knock(&self, who: &Fingerprint) -> crate::Result<Option<Key>> {
        let knock = |renew: &Key| expand(&renew[..], &[b"msgr/v1/knock", &who[..]]);
        self.renew.as_ref().map(knock).transpose()
    }

    /// Queues in which envelopes for us may lie.
    pub(crate) fn inboxes(&self) -> crate::Result<Vec<Queue>> {
        let knock = self.peer.map(|peer| self.knock(&peer)).transpose()?.flatten();
        let knock = knock.map(|s| Invite::queues(&s)).transpose()?.map(|q| q.from_inviter);
        Ok(self.recv.iter().map(|i| i.queue.clone()).chain(knock).collect())
    }

    /// Whether we answer the handshake of theirs after a return from a copy. If both came back, only
    /// one does: the one with the larger fingerprint.
    pub(crate) fn greets(&self, me: &Fingerprint) -> bool {
        // They may have come back before the first letter that would have proved to us who they are.
        matches!(self.stage, Stage::Active)
            || !self.restored && matches!(self.stage, Stage::Invited { answered: Some(_), .. })
            || self.restored && self.peer.is_some_and(|peer| *me > peer)
    }

    pub fn load(tx: &Tx<'_>, id: u32) -> Result<Option<Self>, DbError> {
        tx.get(&contact(id))
    }

    pub fn save(&self, tx: &mut Tx<'_>) -> Result<(), DbError> {
        tx.put(&contact(self.id), self)
    }
}

/// Our place in a group.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Standing {
    /// We are invited, the person decides.
    Invited,
    /// We agreed and are waiting for the list from the admin.
    Agreed,
    Member,
    /// Left, removed, or the group was disbanded.
    Out,
}

/// A channel, §13. We hand out our own posts and only read those of others.
#[derive(Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: u32,
    pub name: String,
    pub at: Onion,
    pub print: Fingerprint,
    /// The read key from the link.
    pub read: Key,
    /// Only the owner has it.
    pub seed: Option<Key>,
    /// The last post: ours or one we have read. Zero means none yet.
    pub last: u32,
    pub hash: Digest,
    pub broken: bool,
    pub unread: u32,
    /// Of the last head made or believed: a later one has a larger number.
    pub version: u64,
    /// The readers may react.
    pub reactions: bool,
    /// Numbers of the pinned posts, in order.
    pub pins: Vec<u32>,
}

impl Channel {
    pub fn new(id: u32, at: Onion, print: Fingerprint, read: Key) -> Self {
        Self {
            id,
            name: String::new(),
            at,
            print,
            read,
            seed: None,
            last: 0,
            hash: Bytes([0; 48]),
            broken: false,
            unread: 0,
            version: 0,
            reactions: false,
            pins: Vec::new(),
        }
    }

    /// The posts that are still counted.
    pub(crate) fn recent(&self) -> RangeInclusive<u32> {
        self.last.saturating_sub(WINDOW - 1).max(1)..=self.last
    }
}

/// As many kinds of reactions as there are in `reactions::USUAL`.
pub const KINDS: usize = 24;

/// What the readers of a channel think of one post: how many, and never who.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Tally {
    pub views: u32,
    pub kinds: [u32; KINDS],
}

/// A post of a channel apart from its letter. It stays after the letter was deleted, or a pinned one would come again.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Echo {
    /// Its letter here, zero if there is none.
    pub seq: u64,
    pub tally: Tally,
    /// What we say: whether we have seen it, and our reaction as in `echoes::Word`.
    pub said: (bool, u8),
    /// What of it the owner has got.
    pub known: (bool, u8),
    /// What of it is in `tally`.
    pub counted: (bool, u8),
    /// What is on its way, until it is clear that it has arrived.
    pub going: Option<(Once, (bool, u8))>,
    pub told_ms: u64,
    /// Of a pinned one that came before the others: the one that comes in its turn has to be the same.
    pub ahead: Option<Digest>,
}

/// What stands under a post of a channel besides the reactions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Echoed {
    pub views: u32,
    /// One may react to it.
    pub open: bool,
}

/// An invitee or a member as the admin sees them.
#[derive(Clone, Serialize, Deserialize)]
pub struct Guest {
    pub peer: Fingerprint,
    pub seat: Seat,
    pub standing: Standing,
    /// The epoch of the list last sent to them, and of the one whose receipt they confirmed.
    pub sent: u32,
    pub told: u32,
}

/// A group, §12. The creator keeps the list, letters go over ordinary pairs of contacts.
#[derive(Clone, Serialize, Deserialize)]
pub struct Group {
    pub id: u32,
    pub group: GroupId,
    pub name: String,
    /// Our name in it.
    pub me: String,
    pub leader: Fingerprint,
    pub standing: Standing,
    pub seat: Seat,
    pub epoch: u32,
    pub list: Digest,
    pub members: Vec<Entry>,
    /// The latest epoch we have heard of from members.
    pub heard: u32,
    /// Someone has a different list of the same epoch: either they or the admin lies.
    pub split: bool,
    pub unread: u32,
    /// The record stays after removal too: late letters must be answered that we are not there.
    pub shown: bool,
    /// Only the leader's: the list came back from a copy, and somebody may have been removed since. Until the person has
    /// looked through it, it goes to nobody, and neither do letters.
    pub unsure: bool,
    /// Only for the admin.
    pub guests: Vec<Guest>,
    /// When one may ask again to get acquainted, or answer such a request.
    pub asks: Vec<(Fingerprint, u64)>,
    /// Those who have agreed and wait for the next list, and when the last one for such people was made.
    pub coming: Vec<Entry>,
    pub given_ms: u64,
}

impl Group {
    pub fn load(tx: &Tx<'_>, id: u32) -> Result<Option<Self>, DbError> {
        tx.get(&group(id))
    }

    pub fn save(&self, tx: &mut Tx<'_>) -> Result<(), DbError> {
        tx.put(&group(self.id), self)
    }

    pub fn member(&self, peer: &Fingerprint) -> Option<&Entry> {
        self.members.iter().find(|m| m.peer == *peer)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum MessageStatus {
    Waiting,
    /// The other side or a mailbox accepted the letter.
    Sent,
    Delivered,
    Failed,
    /// The sender took the file back before it was whole.
    Cancelled,
    /// Incoming.
    Received,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Photo {
        width: u16,
        height: u16,
    },
    Voice {
        ms: u32,
    },
    Video {
        width: u16,
        height: u16,
        ms: u32,
    },
    /// A short square video, shown in a circle.
    Circle {
        ms: u32,
    },
    /// Anything else: it is only saved, never opened.
    File,
    /// A place to be seen once, read by `Client::spot`. Any other place is `Body::Spot`.
    Spot,
    /// Somebody's own sticker, opened by `Client::sticker`. Nothing in `ms`: it does not move.
    Sticker {
        width: u16,
        height: u16,
        ms: u32,
    },
    /// A set of stickers, opened by `Client::set_in`. Its name stands where a file has its own.
    Set {
        count: u16,
    },
}

impl From<msgr_pack::Shape> for Kind {
    fn from(s: msgr_pack::Shape) -> Self {
        Self::Sticker { width: s.width, height: s.height, ms: s.ms }
    }
}

/// A file on its way into a letter.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Attached {
    pub kind: Kind,
    pub blob: u64,
    /// Only files and sets of stickers have names.
    pub name: String,
    /// Gone for good once it has been seen or heard. Not for `Kind::File`.
    pub once: bool,
}

/// What a person has not sent yet.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Draft {
    pub text: Styled,
    pub file: Option<Attached>,
    /// As it has been typed so far.
    pub list: Option<Checklist>,
}

impl Draft {
    pub(crate) fn blob(&self) -> Option<u64> {
        self.file.as_ref().map(|f| f.blob)
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Body {
    Text(Styled),
    /// `ready` means the whole file is on the device.
    Media {
        kind: Kind,
        blob: u64,
        size: u32,
        name: String,
        ready: bool,
        /// Whoever gets it opens it with `Client::open_once`, and only once.
        once: bool,
    },
    Spot(Spot),
    List(Checklist),
    /// The person in `from` is now in the group or no longer in it.
    Joined,
    Left,
    /// Someone changed the lifetime of new letters, 0 means they no longer disappear.
    Timer(u32),
    /// The other person calls themselves this from now on. They stay under the name they had here.
    Called(String),
    /// Whoever is in `from`, or either of the two, has pinned this letter or taken it off. It may be gone by now.
    Pinned {
        seq: u64,
        on: bool,
    },
    Sticker(Sticker),
}

/// A sticker of the program itself: the pictures are in the crate `msgr-stickers`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Sticker {
    pub set: u8,
    pub number: u8,
    /// What it says, for those who do not have it, and in the list of chats.
    pub emoji: String,
}

impl Body {
    /// A letter, not a service line.
    pub fn is_letter(&self) -> bool {
        !matches!(
            self,
            Self::Joined | Self::Left | Self::Timer(_) | Self::Called(_) | Self::Pinned { .. }
        )
    }
}

/// A list whose points everybody in the chat can tick.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Checklist {
    /// May be empty.
    pub title: String,
    pub points: Vec<String>,
}

impl Checklist {
    /// What of it can be sent: lines of plain text, and no empty points.
    #[must_use]
    pub fn clean(&self) -> Self {
        let points = self.points.iter().map(|p| clean_point(p)).filter(|p| !p.is_empty());
        Self { title: clean_point(&self.title), points: points.collect() }
    }

    /// Everybody reads the same out of the same lines, or a tick would stand at another point for others.
    pub fn read(lines: &str) -> Option<Self> {
        let mut lines = lines.split('\n').map(Into::into);
        let title = lines.next()?;
        let list = Self { title, points: lines.take(MAX_POINTS).collect() }.clean();
        (!list.points.is_empty()).then_some(list)
    }

    /// The title and then the points, as they go over the network, are searched and are copied.
    pub fn lines(&self) -> String {
        [&self.title]
            .into_iter()
            .chain(&self.points)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A place on the Earth. Degrees are multiplied by ten million, accuracy is in metres.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Spot {
    pub lat: i32,
    pub lon: i32,
    pub accuracy: u32,
}

impl Spot {
    const DEGREE: u32 = 10_000_000;

    pub(crate) fn valid(&self) -> bool {
        self.lat.unsigned_abs() <= 90 * Self::DEGREE
            && self.lon.unsigned_abs() <= 180 * Self::DEGREE
    }
}

/// The lifetime of new letters in a chat.
#[derive(Clone, Serialize, Deserialize)]
pub struct Timer {
    pub number: u32,
    pub seconds: u32,
}

/// The lifetime of one letter. Our own ages from sending, another's from reading: until then there is no time.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Fading {
    pub seconds: u32,
    pub since: Option<u64>,
}

/// What a person has put on a letter.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Said {
    /// Empty means they took it away. The record stays: otherwise a late earlier one would come back.
    Smile(String),
    /// The points of a list they have ticked, a bit each.
    Ticks(u32),
    /// They have pinned it or taken it off. Whoever did that last is right, unlike with the other two.
    Pin(bool),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Reaction {
    pub peer: Fingerprint,
    /// One of each kind for a person.
    pub said: Said,
    pub time_ms: u64,
    pub id: MessageId,
}

/// Reactions to one letter.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Reactions {
    pub all: Vec<Reaction>,
    /// The letter itself is not here yet, and we have been waiting for it since this time.
    pub lost: Option<u64>,
    /// It has been here and was erased at the time in `lost`: nothing is kept about it any more.
    pub gone: bool,
}

/// Which points of a list somebody has ticked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ticked {
    pub peer: Fingerprint,
    pub mine: bool,
    /// Empty: we do not know them any more. Our own one is empty as well.
    pub name: String,
    /// Their chat, if it may be shown.
    pub contact: Option<u32>,
    pub marks: u32,
}

/// Equal reactions to a letter.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Reacted {
    pub emoji: String,
    pub count: usize,
    pub mine: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Message {
    pub seq: u64,
    pub time_ms: u64,
    pub outgoing: bool,
    pub status: MessageStatus,
    pub body: Body,
    /// The same for everyone who got this letter.
    pub id: MessageId,
    /// `letter_tag`: lines that are not letters have none.
    pub tag: MessageId,
    /// Who wrote into the group: the fingerprint and the name from the member list.
    pub from: Option<(Fingerprint, String)>,
    /// The tag of the letter this is a reply to.
    pub reply: Option<MessageId>,
    /// The story it is about.
    pub story: Option<About>,
    /// How many parts nobody has accepted yet and how many are not confirmed, over all recipients.
    pub unplaced: u16,
    pub unacked: u16,
    /// For how many people the letter is meant, and how many it did not reach in the whole period.
    pub people: u8,
    pub missed: u8,
    /// It goes together with the letter: whatever erases one erases the other.
    pub translation: Option<Translation>,
    /// The number of a post in the log of its channel. Zero: it is not one.
    pub post: u32,
    /// The rest is stored separately, `Client::messages` adds it.
    #[serde(skip)]
    pub fading: Option<Fading>,
    #[serde(skip)]
    pub reactions: Vec<Reacted>,
    /// Who has ticked anything in this list, whoever did it first stands first.
    #[serde(skip)]
    pub ticks: Vec<Ticked>,
    /// The letter being replied to. `None` with `reply` means we do not have it: it disappeared or came before we were there.
    #[serde(skip)]
    pub quote: Option<Quote>,
    /// Our own copy of the story in `story`. `None`: it is over.
    #[serde(skip)]
    pub scene: Option<Scene>,
    /// How many chunks of the file are here already and how many there are, while it is on the way.
    #[serde(skip)]
    pub progress: Option<(usize, usize)>,
    /// The file is not coming until the person asks for it.
    #[serde(skip)]
    pub held: bool,
    /// A one-time file that is no longer here: seen, or, if it was ours, delivered to everyone.
    #[serde(skip)]
    pub spent: bool,
    /// Of posts alone.
    #[serde(skip)]
    pub echo: Option<Echoed>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct About {
    pub id: MessageId,
    /// A smile and not an answer that happens to be one.
    pub reaction: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Scene {
    pub kind: Kind,
    pub blob: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Quote {
    pub seq: u64,
    pub outgoing: bool,
    pub from: Option<(Fingerprint, String)>,
    pub body: Body,
}

/// What the device has made of a letter in another language.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Translation {
    pub from: String,
    pub to: String,
    /// `None`: there was nothing to translate, and it need not be tried again.
    pub text: Option<Styled>,
    /// The person wants to see the letter as it came.
    pub original: bool,
}

/// A way between two languages that the person has asked for.
#[derive(Clone, Serialize, Deserialize)]
pub struct Tongue {
    pub way: (String, String),
    pub files: Vec<Part>,
    /// They come past Tor: the person has said so.
    pub direct: bool,
}

/// Its file lies like those of letters and belongs to none of them.
#[derive(Clone, Serialize, Deserialize)]
pub struct Part {
    pub file: Listed,
    pub blob: u64,
    pub whole: bool,
}

/// What the person did with a chat in the list.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Corner {
    pub pinned: bool,
    /// The password mark without which the chat is not shown.
    pub hidden: Option<Key>,
    /// Letters are translated here as they come on the screen, beginning with this one: older ones only by hand.
    pub tongue: Option<u64>,
}

impl Message {
    /// Whether one may react to it: to a post only while its channel lets, and it is one of the latest.
    pub fn may_react(&self) -> bool {
        self.post == 0 || self.echo.is_some_and(|echo| echo.open)
    }

    /// What stands on the screen in place of the letter.
    pub fn translated(&self) -> Option<&Styled> {
        self.translation.as_ref().filter(|t| !t.original)?.text.as_ref()
    }

    /// What opens something in the words on the screen. The engine may make what looks like a link: only those of the letter
    /// itself open.
    pub fn links(&self) -> Vec<Link> {
        let Body::Text(text) = &self.body else { return Vec::new() };
        let own = links(&text.plain());
        let Some(made) = self.translated() else { return own };
        let mut all = links(&made.plain());
        all.retain(|link| own.iter().any(|own| own.address == link.address));
        all
    }

    /// `sent` holds the part counters of an outgoing message; others have none.
    pub fn new(seq: u64, time_ms: u64, body: Body, sent: Option<(u16, u8)>) -> Self {
        let (parts, people) = sent.unwrap_or_default();
        let status = if sent.is_some() { MessageStatus::Waiting } else { MessageStatus::Received };
        let (id, from) = (MessageId::default(), None);
        let outgoing = sent.is_some();
        let (unplaced, unacked) = (parts, parts);
        Self {
            seq,
            time_ms,
            outgoing,
            status,
            body,
            id,
            tag: id,
            from,
            reply: None,
            story: None,
            unplaced,
            unacked,
            people,
            missed: 0,
            translation: None,
            post: 0,
            fading: None,
            reactions: Vec::new(),
            ticks: Vec::new(),
            quote: None,
            scene: None,
            progress: None,
            held: false,
            spent: false,
            echo: None,
        }
    }

    /// The status from the counters. A final "not delivered" does not change any more.
    pub fn settle(&mut self) {
        if !matches!(self.status, MessageStatus::Waiting | MessageStatus::Sent) {
            return;
        }
        if self.missed >= self.people {
            self.status = MessageStatus::Failed;
        } else if self.unacked == 0 {
            self.status = MessageStatus::Delivered;
        } else if self.unplaced == 0 {
            self.status = MessageStatus::Sent;
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Payload {
    Content {
        id: MessageId,
        raw: Zeroizing<Vec<u8>>,
    },
    /// The finished plaintext of a handshake envelope.
    Handshake {
        plain: Vec<u8>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Outgoing {
    pub contact: u32,
    /// The chat the letter belongs to: the contact itself or a group.
    pub chat: u32,
    pub payload: Payload,
    /// For the handshake; for content the address is taken from the contact.
    pub to: Option<Queue>,
    /// The message in the history whose status must be changed.
    pub message: Option<u64>,
    /// The file transfer this letter is about.
    pub upload: Option<u64>,
    /// Do not wait for a confirmation and do not resend (the confirmations themselves).
    pub once: bool,
    pub envelope: Option<Vec<u8>>,
    /// A ready errand for a neighbor with this envelope. One for all: otherwise every exchange would multiply them.
    pub relay: Option<Vec<u8>>,
    /// Copies of it that we carry for neighbours: they go when the letter is taken back.
    pub copies: Vec<[u8; 16]>,
    pub sealed_ms: u64,
    pub tries: u32,
    /// The last time it was left in a mailbox of ours.
    pub ours: bool,
    pub next_ms: u64,
    pub created_ms: u64,
}

impl Outgoing {
    pub fn new(contact: u32, payload: Payload, now: u64) -> Self {
        Self {
            contact,
            chat: contact,
            payload,
            to: None,
            message: None,
            upload: None,
            once: false,
            envelope: None,
            relay: None,
            copies: Vec::new(),
            sealed_ms: 0,
            tries: 0,
            ours: false,
            next_ms: 0,
            created_ms: now,
        }
    }
}

/// A letter to a member of `group` whom we have not met yet.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Later {
    pub group: u32,
    pub peer: Fingerprint,
}

/// A file for one recipient: it is stored once, and each has their own key.
#[derive(Clone, Serialize, Deserialize)]
pub struct Upload {
    pub id: u64,
    pub contact: u32,
    pub chat: u32,
    pub message: u64,
    pub blob: u64,
    pub key: Key,
    pub kind: Kind,
    pub once: bool,
    pub name: String,
    pub hash: Digest,
    pub size: u32,
    /// The letter about the file is in the mailbox: which chunks are still to be put there too.
    /// Usually the recipient takes them from us themselves.
    pub left: Vec<u16>,
    /// How many times `left` has been filled: the answers to requests of the time before do not count.
    pub round: u32,
    /// That letter lies in our own mailbox, not in theirs.
    pub home: bool,
    /// Which of the mailboxes, counted from that one: those before it had no room.
    pub turn: u8,
    /// These chunks are still counted in `Message::unplaced`.
    pub owes: bool,
    pub next_ms: u64,
    pub tries: u32,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Download {
    pub contact: u32,
    pub chat: u32,
    /// The message number at the sender: it is what we confirm when the file is assembled.
    pub id: MessageId,
    /// The key of the mark that we have seen this letter.
    pub seen: Vec<u8>,
    pub message: u64,
    pub blob: u64,
    pub key: Key,
    pub size: u32,
    pub hash: Digest,
    #[serde(with = "bits")]
    pub have: Vec<bool>,
    /// A story: it lies in the mailbox of its author, and many have its key.
    pub story: bool,
    /// Too big to come by itself, or paused: waits for the person.
    pub held: bool,
    pub next_ms: u64,
    pub tries: u32,
    pub created_ms: u64,
}

/// As many marks as a file has pieces, without the tail of those not set: whoever announces a big file must not make us
/// keep 16 KiB about it.
mod bits {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(all: &[bool], s: S) -> Result<S::Ok, S::Error> {
        let byte =
            |eight: &[bool]| eight.iter().rev().fold(0, |byte, on| byte << 1 | u8::from(*on));
        let mut bytes: Vec<u8> = all.chunks(8).map(byte).collect();
        bytes.truncate(bytes.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1));
        (all.len() as u16, bytes).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<bool>, D::Error> {
        let (len, bytes) = <(u16, Vec<u8>)>::deserialize(d)?;
        let on =
            |i: u16| bytes.get(usize::from(i / 8)).is_some_and(|byte| byte >> (i % 8) & 1 == 1);
        Ok((0..len).map(on).collect())
    }
}

/// A long text not yet fully assembled.
#[derive(Clone, Serialize, Deserialize)]
pub struct Partial {
    pub time_ms: u64,
    pub parts: Vec<Option<Vec<u8>>>,
    /// The marks that its parts were seen, and their numbers.
    pub marks: Vec<(Vec<u8>, MessageId)>,
    /// It is to disappear, and a backup takes none of it.
    pub fades: bool,
}

/// Another's record that we carry without the internet (§11).
#[derive(Clone, Serialize, Deserialize)]
pub struct Foreign {
    pub kind: u8,
    pub data: Vec<u8>,
    pub time_ms: u64,
}

/// The memory of records seen: so as not to accept them again from every neighbor.
#[derive(Clone, Serialize, Deserialize)]
pub struct Known {
    pub hash: [u8; 16],
    pub kind: u8,
    /// The number of the record if we keep it.
    pub seq: Option<u64>,
    /// It was for us. We carry it further all the same: a letter that is named to neighbours but
    /// never given would tell them whose it is.
    pub own: bool,
    pub time_ms: u64,
}

pub fn media_content(u: &Upload) -> Media {
    let (kind, duration_ms, width, height) = match u.kind {
        Kind::Photo { width, height } => (MediaKind::Photo, 0, width, height),
        Kind::Voice { ms } => (MediaKind::Voice, ms, 0, 0),
        Kind::Video { width, height, ms } => (MediaKind::Video, ms, width, height),
        Kind::Circle { ms } => (MediaKind::Circle, ms, 0, 0),
        Kind::File => (MediaKind::File, 0, 0, 0),
        Kind::Spot => (MediaKind::Spot, 0, 0, 0),
        Kind::Sticker { width, height, ms } => (MediaKind::Sticker, ms, width, height),
        Kind::Set { count } => (MediaKind::Set, 0, count, 0),
    };
    let (key, name, once) = (u.key.clone(), u.name.clone(), u.once);
    Media { kind, once, key, size: u.size, hash: u.hash, duration_ms, width, height, name }
}

pub fn media_kind(m: &Media) -> Kind {
    match m.kind {
        MediaKind::Photo => Kind::Photo { width: m.width, height: m.height },
        MediaKind::Voice => Kind::Voice { ms: m.duration_ms },
        MediaKind::Video => Kind::Video { width: m.width, height: m.height, ms: m.duration_ms },
        MediaKind::Circle => Kind::Circle { ms: m.duration_ms },
        MediaKind::File => Kind::File,
        MediaKind::Spot => Kind::Spot,
        MediaKind::Sticker => Kind::Sticker { width: m.width, height: m.height, ms: m.duration_ms },
        MediaKind::Set => Kind::Set { count: m.width },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record with a one-letter key would get into the scan of records of that kind and break it.
    #[test]
    fn marks_of_pieces_take_little_room() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Have(#[serde(with = "bits")] Vec<bool>);
        for (set, size) in [(vec![], 4), (vec![0], 5), (vec![9, 16_383], 2053)] {
            let have = Have((0..16_384).map(|i| set.contains(&i)).collect());
            let raw = postcard::to_allocvec(&have).unwrap();
            assert!(raw.len() <= size, "{}", raw.len());
            assert_eq!(postcard::from_bytes::<Have>(&raw).unwrap(), have);
        }
        for all in
            [vec![], vec![true; 3], vec![false, true, true, false, false, true, false, true, true]]
        {
            let raw = postcard::to_allocvec(&Have(all.clone())).unwrap();
            assert_eq!(postcard::from_bytes::<Have>(&raw).unwrap().0, all);
        }
    }

    #[test]
    fn single_records_stay_out_of_the_lists() {
        let own = [
            SETTINGS,
            SEED,
            SHARE,
            ENTRIES,
            CONTACT_COUNTER,
            COUNTER,
            LETTERS_SIZE,
            CHUNKS_SIZE,
            CARD,
            AUDIENCE,
            BLOCKED,
            BORN,
        ];
        assert_eq!(std::collections::HashSet::from(own).len(), own.len());
        for key in own.into_iter().chain(crate::db::LOCKS) {
            assert!(!TAGS.contains(&key[0]), "{}", String::from_utf8_lossy(key));
        }
    }
}
