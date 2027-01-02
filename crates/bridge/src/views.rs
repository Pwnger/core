//! What the app sees. Ids are `i64`, counters `i32`: unsigned numbers are awkward in Kotlin.

use std::os::unix::net::UnixStream;

use msgr_core::blocked::BlockedView;
use msgr_core::channels::ChannelView;
use msgr_core::client::ContactView;
use msgr_core::groups::{GroupView, MemberView};
use msgr_core::media;
use msgr_core::model::{
    Attached, Body, Checklist, Draft, Kind, Message, MessageStatus, Spot, Standing as InGroup,
    Sticker, Translation,
};
use msgr_core::styled::{self, Styled, links};
use msgr_core::tongues::{Had, Heard, Offer};
use msgr_core::{model, shelf, stories};
use msgr_net::net::State;

use crate::text::{Address, Words, addresses};

/// The core counts in ten-millionths of a degree.
pub const DEGREE: f64 = 1e7;

pub fn count(n: impl TryInto<i32>) -> i32 {
    n.try_into().unwrap_or(i32::MAX)
}

#[derive(uniffi::Enum)]
pub enum Link {
    Off,
    /// Readiness in percent.
    Starting {
        percent: i32,
    },
    Ready,
    Blocked,
    /// The phone has no network at all: nothing is tried until one appears.
    Offline,
}

#[derive(uniffi::Record)]
pub struct Status {
    pub link: Link,
    /// Our own mailbox answers; `None` means there is none or there is no connection.
    pub mailbox: Option<bool>,
    pub waiting: i32,
    pub offline: bool,
    /// There is no connection of our own, but answers come through people nearby.
    pub carried: bool,
    pub share: bool,
    pub nearby: i32,
}

impl From<msgr_core::client::Status> for Status {
    fn from(s: msgr_core::client::Status) -> Self {
        let link = match s.net {
            State::Off => Link::Off,
            State::Starting(percent) => Link::Starting { percent: percent.into() },
            State::Ready => Link::Ready,
            State::Blocked => Link::Blocked,
            State::Offline => Link::Offline,
        };
        Self {
            link,
            mailbox: s.mailbox,
            waiting: count(s.waiting),
            offline: s.offline,
            carried: s.carried,
            share: s.share,
            nearby: count(s.nearby),
        }
    }
}

#[derive(uniffi::Record)]
pub struct Contact {
    pub id: i64,
    pub name: String,
    pub confirmed: bool,
    pub verified: bool,
    pub expired: bool,
    pub unread: i32,
    pub online: bool,
    pub same_as: Option<String>,
    pub via: Option<String>,
    pub pinned: bool,
    /// Hidden, but its password has been typed: otherwise it would not be here.
    pub hidden: bool,
    /// Nothing from them is shown, here or in a group.
    pub blocked: bool,
    /// What they say about themselves.
    pub about: String,
    /// What they call themselves, if it is not the name they are shown under.
    pub calls: Option<String>,
    pub photo: Option<Portrait>,
}

/// A photo of a person and the day they set it.
#[derive(uniffi::Record)]
pub struct Portrait {
    pub blob: i64,
    pub since_ms: i64,
}

impl From<model::Face> for Portrait {
    fn from(f: model::Face) -> Self {
        Self { blob: f.blob.cast_signed(), since_ms: i64::from(f.since) * 1000 }
    }
}

/// What we say about ourselves.
#[derive(uniffi::Record)]
pub struct Card {
    pub name: String,
    pub about: String,
    pub photo: Option<Portrait>,
}

/// A list of contacts. It never leaves this device.
#[derive(uniffi::Record)]
pub struct Roster {
    pub id: i64,
    pub name: String,
    pub people: Vec<i64>,
}

impl From<model::List> for Roster {
    fn from(l: model::List) -> Self {
        Self {
            id: l.id.into(),
            name: l.name,
            people: l.people.into_iter().map(Into::into).collect(),
        }
    }
}

/// Who is shown our stories: everybody but those named here, or only them.
#[derive(uniffi::Record)]
pub struct Audience {
    pub all: bool,
    pub people: Vec<i64>,
    pub lists: Vec<i64>,
}

impl From<ContactView> for Contact {
    fn from(c: ContactView) -> Self {
        Self {
            id: c.id.into(),
            name: c.name,
            confirmed: c.confirmed,
            verified: c.verified,
            expired: c.expired,
            unread: count(c.unread),
            online: c.online,
            same_as: c.same_as,
            via: c.via,
            pinned: c.pinned,
            hidden: c.hidden,
            blocked: c.blocked,
            about: c.about,
            calls: c.calls,
            photo: c.photo.map(Into::into),
        }
    }
}

#[derive(uniffi::Enum)]
pub enum Loading {
    /// Nobody has asked for it yet.
    No,
    Comes {
        percent: i32,
    },
    Failed,
    Ready,
}

/// A story of a contact.
#[derive(uniffi::Record)]
pub struct Story {
    pub contact: i64,
    pub id: Vec<u8>,
    pub time_ms: i64,
    pub seen: bool,
    pub state: Loading,
    pub content: Content,
}

fn shown(kind: Kind, blob: u64, size: u32, ready: bool) -> Content {
    Body::Media { kind, blob, size, name: String::new(), ready, once: false }.into()
}

impl From<stories::Theirs> for Story {
    fn from(s: stories::Theirs) -> Self {
        let (state, blob) = match s.state {
            stories::Loaded::No => (Loading::No, None),
            stories::Loaded::Comes { here, all } => {
                (Loading::Comes { percent: count(here * 100 / all.max(1)) }, None)
            }
            stories::Loaded::Failed => (Loading::Failed, None),
            stories::Loaded::Ready(blob) => (Loading::Ready, Some(blob)),
        };
        Self {
            contact: s.contact.into(),
            id: s.id.to_vec(),
            time_ms: s.time_ms.cast_signed(),
            seen: s.seen,
            state,
            content: shown(s.kind, blob.unwrap_or(0), s.size, blob.is_some()),
        }
    }
}

#[derive(uniffi::Record)]
pub struct Viewer {
    pub contact: i64,
    pub time_ms: i64,
}

/// A story of ours: who it was for and who has seen it.
#[derive(uniffi::Record)]
pub struct Own {
    pub seq: i64,
    pub time_ms: i64,
    pub content: Content,
    pub people: i32,
    pub seen: Vec<Viewer>,
    /// How much of it lies in our mailbox; nothing — people know of it already.
    pub percent: Option<i32>,
}

impl From<stories::Mine> for Own {
    fn from(s: stories::Mine) -> Self {
        let (here, all) = s.placed.unwrap_or_default();
        let viewer = |(contact, at): (u32, u64)| Viewer {
            contact: contact.into(),
            time_ms: at.cast_signed(),
        };
        Self {
            seq: s.seq.cast_signed(),
            time_ms: s.time_ms.cast_signed(),
            content: shown(s.kind, s.blob, 0, true),
            people: count(s.people),
            seen: s.seen.into_iter().map(viewer).collect(),
            percent: (!s.told).then(|| count(here * 100 / all.max(1))),
        }
    }
}

#[derive(uniffi::Enum)]
pub enum Standing {
    Invited,
    Agreed,
    Member,
    Out,
}

#[derive(uniffi::Record)]
pub struct Member {
    pub peer: Vec<u8>,
    pub name: String,
    pub leader: bool,
    pub me: bool,
    pub contact: Option<i64>,
    pub verified: bool,
    /// Nothing from them is shown.
    pub blocked: bool,
}

impl From<MemberView> for Member {
    fn from(m: MemberView) -> Self {
        Self {
            peer: m.peer.to_vec(),
            name: m.name,
            leader: m.leader,
            me: m.me,
            contact: m.contact.map(Into::into),
            verified: m.verified,
            blocked: m.blocked,
        }
    }
}

/// Somebody of whom nothing is shown.
#[derive(uniffi::Record)]
pub struct Blocked {
    pub peer: Vec<u8>,
    pub name: String,
    pub photo: Option<Portrait>,
}

impl From<BlockedView> for Blocked {
    fn from(b: BlockedView) -> Self {
        Self { peer: b.peer.to_vec(), name: b.name, photo: b.photo.map(Into::into) }
    }
}

#[derive(uniffi::Record)]
pub struct Group {
    pub id: i64,
    pub name: String,
    pub me: String,
    pub leads: bool,
    pub standing: Standing,
    pub unread: i32,
    pub members: Vec<Member>,
    pub invited: Vec<Member>,
    pub leader: String,
    pub split: bool,
    pub stale: bool,
    /// We lead it, and the list came back from a backup: until it is confirmed nobody gets it.
    pub unsure: bool,
    pub pinned: bool,
    pub hidden: bool,
}

impl From<GroupView> for Group {
    fn from(g: GroupView) -> Self {
        Self {
            id: g.id.into(),
            name: g.name,
            me: g.me,
            leads: g.leads,
            standing: match g.standing {
                InGroup::Invited => Standing::Invited,
                InGroup::Agreed => Standing::Agreed,
                InGroup::Member => Standing::Member,
                InGroup::Out => Standing::Out,
            },
            unread: count(g.unread),
            members: g.members.into_iter().map(Into::into).collect(),
            invited: g.invited.into_iter().map(Into::into).collect(),
            leader: g.leader,
            split: g.split,
            stale: g.stale,
            unsure: g.unsure,
            pinned: g.pinned,
            hidden: g.hidden,
        }
    }
}

#[derive(uniffi::Record)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    pub mine: bool,
    pub link: String,
    pub unread: i32,
    pub online: bool,
    pub broken: bool,
    pub pinned: bool,
    /// The readers may react.
    pub reactions: bool,
    pub hidden: bool,
}

impl From<ChannelView> for Channel {
    fn from(c: ChannelView) -> Self {
        Self {
            id: c.id.into(),
            name: c.name,
            mine: c.mine,
            link: c.link.to_string(),
            unread: count(c.unread),
            online: c.online,
            broken: c.broken,
            pinned: c.pinned,
            reactions: c.reactions,
            hidden: c.hidden,
        }
    }
}

#[derive(uniffi::Enum)]
pub enum Content {
    Text {
        words: Words,
        links: Vec<Address>,
        /// The words for a list of chats, a quote or a notification: what is hidden cannot be read in them.
        veiled: String,
        /// The beginning, if it is a long one: the whole is shown when the person asks.
        short: Option<Words>,
    },
    Photo {
        blob: i64,
        width: i32,
        height: i32,
        ready: bool,
    },
    Voice {
        blob: i64,
        ms: i64,
        ready: bool,
    },
    Video {
        blob: i64,
        width: i32,
        height: i32,
        ms: i64,
        size: i64,
        ready: bool,
    },
    /// A square video that is shown as a circle.
    Circle {
        blob: i64,
        ms: i64,
        size: i64,
        ready: bool,
    },
    /// Any file: it may only be saved to the phone, never opened from here.
    File {
        blob: i64,
        name: String,
        size: i64,
        ready: bool,
    },
    /// Where the sender is: degrees and metres.
    Spot {
        lat: f64,
        lon: f64,
        accuracy: i32,
    },
    /// A place for one viewing: where it is, only `place` tells.
    Place {
        blob: i64,
        ready: bool,
    },
    Joined,
    Left,
    /// Points that everybody in the chat can tick. Not `List`: in Kotlin it would hide the one of the language.
    Checklist {
        list: Listed,
    },
    /// The lifetime of new messages was changed; 0 means they no longer disappear.
    Timer {
        seconds: i32,
    },
    /// The other person calls themselves this from now on.
    Called {
        name: String,
    },
    /// Drawn by the program itself. The emoji stands for it where it is not known or not drawn.
    Sticker {
        set: i32,
        number: i32,
        emoji: String,
    },
    /// A sticker that somebody made of a picture. `ms` is zero if it does not move.
    OwnSticker {
        blob: i64,
        width: i32,
        height: i32,
        ms: i64,
        ready: bool,
    },
    /// A set of stickers that somebody has made, opened by `Session.set_in`.
    Pack {
        blob: i64,
        name: String,
        count: i32,
        ready: bool,
    },
    /// Somebody has pinned this letter to the top of the chat or taken it off. It may be gone by now.
    Pinned {
        seq: i64,
        on: bool,
    },
}

/// A list with points. The title may be empty.
#[derive(Clone, uniffi::Record)]
pub struct Listed {
    pub title: String,
    pub points: Vec<String>,
}

impl From<Checklist> for Listed {
    fn from(Checklist { title, points }: Checklist) -> Self {
        Self { title, points }
    }
}

impl From<Listed> for Checklist {
    fn from(Listed { title, points }: Listed) -> Self {
        Self { title, points }
    }
}

/// Who has ticked which points of a list.
#[derive(uniffi::Record)]
pub struct Ticked {
    pub mine: bool,
    /// Empty: somebody we do not know any more.
    pub name: String,
    /// Their chat, if it may be shown.
    pub contact: Option<i64>,
    /// The numbers of the points.
    pub points: Vec<i32>,
}

impl From<model::Ticked> for Ticked {
    fn from(t: model::Ticked) -> Self {
        let points = (0..32).filter(|point| t.marks >> point & 1 != 0).collect();
        Self { mine: t.mine, name: t.name, contact: t.contact.map(Into::into), points }
    }
}

/// Identical reactions to a message.
#[derive(uniffi::Record)]
pub struct Reacted {
    pub emoji: String,
    pub count: i32,
    pub mine: bool,
}

#[derive(uniffi::Enum)]
pub enum Fate {
    Waiting,
    Sent,
    Delivered,
    Failed,
    /// One of the two sides has given up the file before it arrived.
    Cancelled,
    Received,
}

#[derive(uniffi::Record)]
pub struct Letter {
    pub seq: i64,
    pub time_ms: i64,
    pub outgoing: bool,
    pub fate: Fate,
    pub content: Content,
    /// Who wrote into a group.
    pub from: Option<String>,
    /// How many people the message is meant for and how many it has not reached.
    pub people: i32,
    pub missed: i32,
    /// How many seconds after reading it disappears, 0 means it stays. When exactly is not known at once.
    pub lasts: i32,
    pub due_ms: Option<i64>,
    pub reactions: Vec<Reacted>,
    /// In a list: who ticked something, the earliest first.
    pub ticks: Vec<Ticked>,
    /// This is a reply. The original message may have disappeared, then `quote` is empty.
    pub answers: bool,
    pub quote: Option<Quote>,
    /// How many percent of the attachment have come, and of our own, have gone.
    pub percent: Option<i32>,
    /// The file is big and waits until it is asked for.
    pub held: bool,
    /// The attachment is for one viewing.
    pub once: bool,
    /// And it is over; for our own letter — everyone has got it.
    pub spent: bool,
    /// It is about a story.
    pub tale: Option<Tale>,
    pub turned: Turned,
    /// Of a post in a channel: how many have seen it. `brief` makes it short.
    pub views: Option<i32>,
    /// One may react to it: to a post only while its channel lets and it is one of the latest.
    pub open: bool,
}

/// What the device has made of a letter in another language.
#[derive(uniffi::Enum)]
pub enum Turned {
    No,
    /// `content` is the translation.
    Translated,
    /// There is one, and the person wants to see the letter as it came.
    Original,
}

/// What a letter about a story says of it. The picture is from our own copy, as long as there is one.
#[derive(uniffi::Record)]
pub struct Tale {
    /// The letter is a single smile.
    pub reaction: bool,
    pub scene: Option<Content>,
}

/// The message that was answered.
#[derive(uniffi::Record)]
pub struct Quote {
    pub seq: i64,
    pub outgoing: bool,
    pub from: Option<String>,
    pub content: Content,
}

#[derive(uniffi::Record)]
pub struct Finding {
    pub chat: i64,
    pub letter: Letter,
    /// The letter as one line; for a long one, the part around the match.
    pub excerpt: String,
}

impl From<shelf::Found> for Finding {
    fn from(f: shelf::Found) -> Self {
        Self { chat: f.chat.into(), letter: f.message.into(), excerpt: f.excerpt }
    }
}

impl From<Spot> for Content {
    fn from(Spot { lat, lon, accuracy }: Spot) -> Self {
        Self::Spot {
            lat: f64::from(lat) / DEGREE,
            lon: f64::from(lon) / DEGREE,
            accuracy: count(accuracy),
        }
    }
}

fn written(text: Styled, links: Vec<styled::Link>) -> Content {
    Content::Text {
        links: addresses(&text.plain(), links),
        veiled: text.veiled(),
        short: text.head().map(Into::into),
        words: text.into(),
    }
}

impl From<Body> for Content {
    fn from(body: Body) -> Self {
        match body {
            Body::Text(text) => {
                let links = links(&text.plain());
                written(text, links)
            }
            Body::List(list) => Self::Checklist { list: list.into() },
            Body::Media { kind, blob, size, name, ready, once: _ } => {
                let (blob, size) = (blob.cast_signed(), size.into());
                match kind {
                    Kind::Photo { width, height } => {
                        Self::Photo { blob, width: width.into(), height: height.into(), ready }
                    }
                    Kind::Voice { ms } => Self::Voice { blob, ms: ms.into(), ready },
                    Kind::Video { width, height, ms } => Self::Video {
                        blob,
                        width: width.into(),
                        height: height.into(),
                        ms: ms.into(),
                        size,
                        ready,
                    },
                    Kind::Circle { ms } => Self::Circle { blob, ms: ms.into(), size, ready },
                    Kind::File => Self::File { blob, name, size, ready },
                    Kind::Spot => Self::Place { blob, ready },
                    Kind::Sticker { width, height, ms } => Self::OwnSticker {
                        blob,
                        width: width.into(),
                        height: height.into(),
                        ms: ms.into(),
                        ready,
                    },
                    Kind::Set { count } => Self::Pack { blob, name, count: count.into(), ready },
                }
            }
            Body::Spot(spot) => spot.into(),
            Body::Joined => Self::Joined,
            Body::Left => Self::Left,
            Body::Called(name) => Self::Called { name },
            Body::Sticker(Sticker { set, number, emoji }) => {
                Self::Sticker { set: set.into(), number: number.into(), emoji }
            }
            Body::Pinned { seq, on } => Self::Pinned { seq: seq.cast_signed(), on },
            Body::Timer(seconds) => Self::Timer { seconds: seconds.try_into().unwrap_or(i32::MAX) },
        }
    }
}

impl From<Message> for Letter {
    fn from(m: Message) -> Self {
        Self {
            open: m.may_react(),
            seq: m.seq.cast_signed(),
            time_ms: m.time_ms.cast_signed(),
            outgoing: m.outgoing,
            fate: match m.status {
                MessageStatus::Waiting => Fate::Waiting,
                MessageStatus::Sent => Fate::Sent,
                MessageStatus::Delivered => Fate::Delivered,
                MessageStatus::Failed => Fate::Failed,
                MessageStatus::Cancelled => Fate::Cancelled,
                MessageStatus::Received => Fate::Received,
            },
            // Rust 1.101 for arm64 reads `once` before it knows the kind and then clears only the lowest
            // bit, so a place came out as a one-time one. `black_box` keeps the read inside its branch.
            once: match m.body {
                Body::Media { once, .. } => std::hint::black_box(once),
                _ => false,
            },
            spent: m.spent,
            views: m.echo.map(|echo| count(echo.views)),
            tale: m.story.map(|about| Tale {
                reaction: about.reaction,
                scene: m.scene.map(|s| shown(s.kind, s.blob, 0, true)),
            }),
            turned: match &m.translation {
                Some(Translation { text: Some(_), original, .. }) => {
                    if *original {
                        Turned::Original
                    } else {
                        Turned::Translated
                    }
                }
                _ => Turned::No,
            },
            content: match m.translated() {
                Some(text) => written(text.clone(), m.links()),
                None => m.body.into(),
            },
            from: m.from.map(|(_, name)| name),
            answers: m.reply.is_some(),
            quote: m.quote.map(|q| Quote {
                seq: q.seq.cast_signed(),
                outgoing: q.outgoing,
                from: q.from.map(|(_, name)| name),
                content: q.body.into(),
            }),
            percent: m.progress.map(|(have, all)| count(have * 100 / all.max(1))),
            held: m.held,
            people: m.people.into(),
            missed: m.missed.into(),
            lasts: m.fading.map_or(0, |f| f.seconds.try_into().unwrap_or(i32::MAX)),
            due_ms: m.fading.and_then(|f| f.due()).map(u64::cast_signed),
            reactions: m
                .reactions
                .into_iter()
                .map(|r| Reacted { emoji: r.emoji, count: count(r.count), mine: r.mine })
                .collect(),
            ticks: m.ticks.into_iter().map(Into::into).collect(),
        }
    }
}

/// What a file is, as the other side will see it.
#[derive(Clone, uniffi::Enum)]
pub enum Shape {
    Voice { ms: i64 },
    Video { width: i32, height: i32, ms: i64 },
    Circle { ms: i64 },
    File { name: String },
}

impl Shape {
    pub fn attached(self, blob: i64, once: bool) -> Attached {
        let ms = |ms: i64| ms.try_into().unwrap_or(0);
        let side = |n: i32| n.try_into().unwrap_or(0);
        let (kind, name) = match self {
            Self::Voice { ms: t } => (Kind::Voice { ms: ms(t) }, String::new()),
            Self::Video { width, height, ms: t } => {
                let (width, height) = (side(width), side(height));
                (Kind::Video { width, height, ms: ms(t) }, String::new())
            }
            Self::Circle { ms: t } => (Kind::Circle { ms: ms(t) }, String::new()),
            Self::File { name } => (Kind::File, name),
        };
        Attached { kind, blob: blob.cast_unsigned(), name, once }
    }
}

/// What the person has not sent yet.
#[derive(uniffi::Record)]
pub struct Unsent {
    pub words: Words,
    /// The recording that waits for a decision.
    pub blob: Option<i64>,
    pub shape: Option<Shape>,
    /// It goes for one viewing.
    pub once: bool,
    /// The list that is being written.
    pub list: Option<Listed>,
}

impl From<Draft> for Unsent {
    fn from(d: Draft) -> Self {
        let shape = d.file.as_ref().and_then(|f| match f.kind {
            Kind::Voice { ms } => Some(Shape::Voice { ms: ms.into() }),
            Kind::Circle { ms } => Some(Shape::Circle { ms: ms.into() }),
            // Nothing else is ever left waiting.
            Kind::Photo { .. }
            | Kind::Video { .. }
            | Kind::File
            | Kind::Spot
            | Kind::Sticker { .. }
            | Kind::Set { .. } => None,
        });
        let file = d.file.filter(|_| shape.is_some());
        let once = file.as_ref().is_some_and(|f| f.once);
        let (blob, list) = (file.map(|f| f.blob.cast_signed()), d.list.map(Into::into));
        Self { words: d.text.into(), blob, shape, once, list }
    }
}

/// RGBA pixels, 4 bytes each, without row padding.
#[derive(uniffi::Record)]
pub struct Picture {
    pub width: i32,
    pub height: i32,
    pub rgba: Vec<u8>,
}

impl From<media::Picture> for Picture {
    fn from(p: media::Picture) -> Self {
        Self { width: count(p.width), height: count(p.height), rgba: p.rgba }
    }
}

/// Network settings as a person enters them.
#[derive(uniffi::Record)]
pub struct Network {
    pub bridges: String,
    pub only_bridges: bool,
    /// Two-letter codes.
    pub avoid_entry: Vec<String>,
    pub mailbox: String,
    pub direct: bool,
    /// Traffic that hides when letters go, at the price of the battery.
    pub cover: bool,
}

/// Our own copy of the app's socket: each side closes its own.
#[allow(unsafe_code)]
pub fn adopt(socket: i32) -> std::io::Result<UnixStream> {
    use std::os::fd::BorrowedFd;
    if socket < 0 {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: the app keeps its descriptor open until this call returns.
    let theirs = unsafe { BorrowedFd::borrow_raw(socket) };
    let stream = UnixStream::from(theirs.try_clone_to_owned()?);
    stream.set_nonblocking(true)?;
    Ok(stream)
}

/// A language, and how many bytes are downloaded for it: to read it, and to have letters turned into it, which is the
/// general package. Empty: it cannot be had so.
#[derive(uniffi::Record)]
pub struct TongueOffer {
    pub code: String,
    /// As its own people call it.
    pub name: String,
    pub read: Option<i64>,
    pub own: Option<i64>,
}

/// A chat where letters are translated as they come on the screen.
#[derive(uniffi::Record)]
pub struct TongueHeard {
    /// What most of the last letters are in, if it is not one's own and can be told.
    pub language: Option<String>,
    /// What has to be downloaded for it, `en` for the general package.
    pub missing: Option<String>,
}

impl From<Heard> for TongueHeard {
    fn from(h: Heard) -> Self {
        Self { language: h.language, missing: h.missing }
    }
}

/// A language that is here or on its way.
#[derive(uniffi::Record)]
pub struct TongueHere {
    pub code: String,
    pub name: String,
    /// The general package: letters are turned into it.
    pub own: bool,
    pub size: i64,
    pub got: i64,
    pub ready: bool,
    /// Its files come past Tor.
    pub direct: bool,
}

#[derive(uniffi::Record)]
pub struct Tongues {
    /// The language of the person. Empty: there is no way into it, and another one has to be chosen.
    pub own: Option<String>,
    pub all: Vec<TongueHere>,
    /// Why they are not coming, if it is not for want of a network.
    pub trouble: Option<String>,
}

impl From<Offer> for TongueOffer {
    fn from(o: Offer) -> Self {
        Self {
            code: o.code,
            name: o.name,
            read: o.read.map(Into::into),
            own: o.own.map(Into::into),
        }
    }
}

impl From<Had> for TongueHere {
    fn from(h: Had) -> Self {
        let (size, got) = (h.size.into(), h.got.into());
        Self { code: h.code, name: h.name, own: h.own, size, got, ready: h.ready, direct: h.direct }
    }
}
