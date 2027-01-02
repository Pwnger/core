//! The protocol's own vectors: `docs/vectors/protocol-v2.json`. Clients in Kotlin and Swift are checked against them. `fixed`
//! is computed anew and must match byte for byte; where randomness is involved, a real exchange is recorded and the receiving
//! side is checked.
//! To rewrite them on a deliberate change of the protocol: `MSGR_WRITE_VECTORS=1 cargo test --test vectors`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
// The long list of what must be refused is one macro.
#![recursion_limit = "256"]

use msgr_core::attachments::{chunk_id, mailbox_chunk_id, seal_chunk};
use msgr_core::channels::{self, Head, Post, open_head, open_page, seal_page, sign, sign_head};
use msgr_core::content::{
    Affair, Body, CONTENT, Content, Entry, Glimpse, Media, MediaKind, Profile, Roster, clean_about,
    clean_own_name, group_id, letter_tag,
};
use msgr_core::echoes::{Word, seal_words};
use msgr_core::envelope::{PLAIN, Queue, fragments, parse_fragment};
use msgr_core::handshake::{Pending, Prekey, Session, accept, finish, respond};
use msgr_core::identity::{Identity, Seed, safety_code};
use msgr_core::invite::Invite;
use msgr_core::model::{KINDS, MailTo, Place, Spot, Sticker, Tally};
use msgr_core::ratchet::Ratchet;
use msgr_net::crypto::{Bytes, EcSecret, encapsulate, h384};
use msgr_net::link::{open_reply, open_request, seal_reply, seal_request};
use msgr_net::net::onion;
use msgr_net::pass::{OWNER, Terms, errand_key, hint, issue, ticket};
use msgr_net::store::{self, Request, Response};
use msgr_net::text::encode_link;
use serde_json::{Value, json};
use zeroize::Zeroizing;

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/vectors/protocol-v2.json");
const NOW: u32 = 1_800_000_000;

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(v: &Value) -> Vec<u8> {
    let s = v.as_str().unwrap();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// State in JSON: byte arrays as `hex:` strings.
fn state<T: serde::Serialize>(x: &T) -> Value {
    fn pack(v: Value) -> Value {
        match v {
            Value::Array(a)
                if a.len() >= 8 && a.iter().all(|x| x.as_u64().is_some_and(|n| n < 256)) =>
            {
                let bytes: Vec<u8> = a.iter().map(|x| x.as_u64().unwrap() as u8).collect();
                json!(format!("hex:{}", hex(&bytes)))
            }
            Value::Array(a) => a.into_iter().map(pack).collect(),
            Value::Object(o) => o.into_iter().map(|(k, v)| (k, pack(v))).collect(),
            other => other,
        }
    }
    pack(serde_json::to_value(x).unwrap())
}

fn restore<T: serde::de::DeserializeOwned>(v: &Value) -> T {
    fn unpack(v: &Value) -> Value {
        match v {
            Value::String(s) if s.starts_with("hex:") => json!(unhex(&json!(s[4..]))),
            Value::Array(a) => a.iter().map(unpack).collect(),
            Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), unpack(v))).collect(),
            other => other.clone(),
        }
    }
    serde_json::from_value(unpack(v)).unwrap()
}

fn key(b: u8) -> Zeroizing<[u8; 32]> {
    Zeroizing::new([b; 32])
}

fn identity(b: u8) -> Identity {
    Identity::from_seed(&Seed::from_bytes(&[b; 32])).unwrap()
}

/// The channel log: the beginning, a text and a voice.
fn posts() -> Vec<Post> {
    let print = channels::owner(&key(25)).unwrap().fingerprint();
    let bodies = [
        Body::Unknown,
        Body::Text { part: 0, parts: 1, bytes: "Воду дадут в шесть".into() },
        Body::Media(Media {
            kind: MediaKind::Voice,
            once: false,
            key: key(9),
            size: 4100,
            hash: Bytes([10; 48]),
            duration_ms: 2000,
            width: 0,
            height: 0,
            name: String::new(),
        }),
    ];
    let mut prev = Bytes([0; 48]);
    let post = |(i, body): (u32, _)| {
        let time_ms = u64::from(NOW) * 1000 + u64::from(i);
        let post = Post { number: i + 1, prev, time_ms, name: "Вести".into(), body };
        prev = channels::digest(&print, &post.encode().unwrap());
        post
    };
    (0u32..).zip(bodies).map(post).collect()
}

/// What stands around the log: the last two of its three posts have been seen, the text has reactions and is pinned.
fn head() -> Head {
    let print = channels::owner(&key(25)).unwrap().fingerprint();
    let mut kinds = [0; KINDS];
    (kinds[0], kinds[23]) = (7, 1_200);
    Head {
        version: u64::from(NOW) * 1000 + 9,
        last: 3,
        hash: channels::digest(&print, &posts()[2].encode().unwrap()),
        reactions: true,
        pins: vec![2],
        tallies: vec![
            Tally::default(),
            Tally { views: 10_400, kinds },
            Tally { views: 3, kinds: [0; KINDS] },
        ],
    }
}

/// Everything that has no randomness.
fn fixed() -> Value {
    let (a, b) = (identity(1), identity(2));
    let queue = Queue::new(key(3));
    let at = onion(&key(4));
    let token = queue.token(&at).unwrap();
    let (errand, errand_hint) = queue.errand(&at).unwrap();
    let box_key = key(5);
    let terms = Terms { until: 30_000, megabytes: 50, serial: 7 };
    let pass = issue(&box_key, terms).unwrap();
    let mail = MailTo { at: [6; 32], ticket: Zeroizing::new(ticket(&pass, 9).unwrap()) };
    let place = |service, mailbox| Place { number: 8, service, mailbox };
    let plain: Vec<u8> = (0..PLAIN).map(|i| (i % 251) as u8).collect();
    let group = group_id(&a.fingerprint(), &[23; 8]);
    let entry = |who: &Identity, leader, name: &str| Entry {
        peer: who.fingerprint(),
        leader,
        name: name.into(),
    };
    let mut members = vec![entry(&a, true, "Анна"), entry(&b, false, "Bob")];
    members.sort_by_key(|e| e.peer);
    let roster = Roster { group, epoch: 5, name: "Поход".into(), members, timer: 0 };
    let fading_roster = Roster { timer: 86_400, ..roster.clone() }.encode();
    let roster = roster.encode();
    let list = h384(&[&roster]);
    let in_group = |body| Body::Group { group, epoch: 5, list, body: Box::new(body) };
    let fading = |body| Body::Fading { seconds: 86_400, body: Box::new(body) };
    let mut to = [12; 16];
    to[15] = 0;
    let tag = letter_tag(&a.fingerprint(), &to);
    let affair = |affair| Body::Affair(group, affair);
    let print = channels::owner(&key(25)).unwrap().fingerprint();
    let log = onion(&channels::service(&key(25)).unwrap());
    let read = channels::reading(&key(25)).unwrap();
    let (seat, name) = ([24; 16], || "Поход".to_owned());
    let line = || Body::Text { part: 1, parts: 3, bytes: "привет".into() };
    let smile = Body::Text { part: 0, parts: 1, bytes: "🔥".into() };
    let photo = Media {
        kind: MediaKind::Photo,
        once: false,
        key: key(9),
        size: 123_456,
        hash: Bytes([10; 48]),
        duration_ms: 0,
        width: 512,
        height: 512,
        name: String::new(),
    };
    let said = |photo: Option<Media>| Profile {
        number: NOW,
        since: NOW - 9,
        about: "Вперёд и вверх".into(),
        name: photo.as_ref().map(|_| "Анна".into()).unwrap_or_default(),
        photo,
    };
    // Whatever comes is shown like this.
    let about: Vec<_> = [
        "  Привет,\n\t мир \u{202e}!\r\n",
        "a\u{200b}\u{0}b",
        "\u{2800} \u{3164}\u{fe0f}",
        "e\u{301}\u{302}\u{303}x",
        "\u{391}\u{314}\u{301}\u{345}\u{3b4}\u{3b7}\u{3c2}",
        // Marks of an alphabet that has a use for more of them, and still not for any number.
        "\u{915}\u{94d}\u{937}\u{93f}\u{902}",
        "\u{f40}\u{f71}\u{f72}\u{f74}\u{f7a}\u{f7c}\u{f7e}",
        "1234567890123456789012345678901234567890123456789012345678901234567890",
        // Without the third mark the last one comes first.
        "x\u{301}\u{302}\u{20dd}\u{5b0}",
    ]
    .map(|raw| json!([raw, clean_about(raw)]))
    .into();
    let names: Vec<_> = [
        "Анна 🔒✅ ✔\u{fe0f}🛡\u{fe0f}",
        "Анна ❤\u{fe0f}",
        "✔\u{fe0e}",
        "🔒\u{fe0f}\u{fe0f}Анна",
        "Константин Константинович",
    ]
    .map(|raw| json!([raw, clean_own_name(raw)]))
    .into();
    let bodies = [
        ("text", Body::Text { part: 1, parts: 3, bytes: "привет".into() }),
        ("received", Body::Received(vec![[7; 16], [8; 16]])),
        (
            "photo",
            Body::Media(Media {
                kind: MediaKind::Photo,
                once: false,
                key: key(9),
                size: 123_456,
                hash: Bytes([10; 48]),
                duration_ms: 0,
                width: 2048,
                height: 1536,
                name: String::new(),
            }),
        ),
        (
            "voice",
            Body::Media(Media {
                kind: MediaKind::Voice,
                once: false,
                key: key(9),
                size: 4100,
                hash: Bytes([10; 48]),
                duration_ms: 2000,
                width: 0,
                height: 0,
                name: String::new(),
            }),
        ),
        (
            "voice_once",
            Body::Media(Media {
                kind: MediaKind::Voice,
                once: true,
                key: key(9),
                size: 4100,
                hash: Bytes([10; 48]),
                duration_ms: 2000,
                width: 0,
                height: 0,
                name: String::new(),
            }),
        ),
        ("place_direct", Body::Place(place(Some(at), None))),
        ("place_mailbox", Body::Place(place(None, Some(mail.clone())))),
        ("place_both", Body::Place(place(Some(at), Some(mail.clone())))),
        ("queue", Body::Queue { number: 7, secret: key(3) }),
        ("roster", Body::Roster { part: 0, parts: 1, bytes: roster.clone() }),
        ("group_text", in_group(Body::Text { part: 1, parts: 3, bytes: "привет".into() })),
        (
            "group_voice",
            in_group(Body::Media(Media {
                kind: MediaKind::Voice,
                once: false,
                key: key(9),
                size: 4100,
                hash: Bytes([10; 48]),
                duration_ms: 2000,
                width: 0,
                height: 0,
                name: String::new(),
            })),
        ),
        ("group_invite", affair(Affair::Invite { seat, name: name() })),
        ("group_accept", affair(Affair::Accept { seat, name: name() })),
        ("group_leave", affair(Affair::Leave { seat })),
        (
            "group_introduce",
            affair(Affair::Introduce {
                peer: b.fingerprint(),
                invite: Invite {
                    secret: key(25),
                    inviter: b.fingerprint(),
                    day: NOW / 86_400,
                    place: Place { number: 0, ..place(Some(at), None) },
                }
                .raw(),
            }),
        ),
        (
            "group_ask",
            affair(Affair::Introduce { peer: b.fingerprint(), invite: Vec::new().into() }),
        ),
        ("fading_text", fading(Body::Text { part: 1, parts: 3, bytes: "привет".into() })),
        ("timer", Body::Timer { number: 7, seconds: 86_400 }),
        ("spot", Body::Spot(Spot { lat: -338_567_844, lon: 1_512_152_967, accuracy: 12 })),
        (
            "file",
            Body::Media(Media {
                kind: MediaKind::File,
                once: false,
                key: key(9),
                size: 200_000_000,
                hash: Bytes([10; 48]),
                duration_ms: 0,
                width: 0,
                height: 0,
                name: "отчёт.pdf".into(),
            }),
        ),
        (
            "spot_once",
            Body::Media(Media {
                kind: MediaKind::Spot,
                once: true,
                key: key(9),
                size: 12,
                hash: Bytes([10; 48]),
                duration_ms: 0,
                width: 0,
                height: 0,
                name: String::new(),
            }),
        ),
        (
            "reply",
            Body::Reply {
                to: tag,
                body: Body::Text { part: 1, parts: 3, bytes: "привет".into() }.into(),
            },
        ),
        ("met", Body::Met(Glimpse { slot: 7, tag: [26; 16] })),
        ("enough", Body::Enough(to)),
        ("reaction", Body::Reaction { to: tag, emoji: "👍".into() }),
        ("reaction_removed", Body::Reaction { to: tag, emoji: String::new() }),
        (
            "group_fading_text",
            in_group(fading(Body::Text { part: 1, parts: 3, bytes: "привет".into() })),
        ),
        (
            "story",
            Body::Story(Media { kind: MediaKind::Video, duration_ms: 60_000, ..photo.clone() }),
        ),
        ("watched", Body::Watched(to)),
        ("answer", Body::Answer { story: to, reaction: false, body: line().into() }),
        ("answer_reaction", Body::Answer { story: to, reaction: true, body: smile.into() }),
        ("fading_answer", fading(Body::Answer { story: to, reaction: false, body: line().into() })),
        ("profile", Body::Profile(said(Some(photo)))),
        ("profile_without_photo", Body::Profile(said(None))),
        ("list", Body::List { part: 0, parts: 1, bytes: "Купить\nмолоко\nхлеб".into() }),
        ("ticks", Body::Ticks { to: tag, marks: 1 << 31 | 2 }),
        ("pin", Body::Pin { to: tag, on: true }),
        ("unpin", in_group(Body::Pin { to: tag, on: false })),
        ("sticker", fading(Body::Sticker(Sticker { set: 1, number: 11, emoji: "1️⃣".into() }))),
        (
            "sticker_of_others",
            Body::Media(Media {
                kind: MediaKind::Sticker,
                once: false,
                key: key(9),
                size: 131_072,
                hash: Bytes([10; 48]),
                duration_ms: 1200,
                width: 512,
                height: 64,
                name: String::new(),
            }),
        ),
        (
            "set",
            Body::Media(Media {
                kind: MediaKind::Set,
                once: false,
                key: key(9),
                size: 8192 + 3 * 65_536,
                hash: Bytes([10; 48]),
                duration_ms: 0,
                width: 2,
                height: 0,
                name: "Black cat".into(),
            }),
        ),
    ];
    let contents: serde_json::Map<_, _> = bodies
        .into_iter()
        .map(|(name, body)| {
            let mut id = [11; 16];
            fn part(body: &Body) -> Option<u8> {
                match body {
                    Body::Text { part, .. }
                    | Body::List { part, .. }
                    | Body::Roster { part, .. } => Some(*part),
                    Body::Group { body, .. }
                    | Body::Fading { body, .. }
                    | Body::Reply { body, .. }
                    | Body::Answer { body, .. } => part(body),
                    _ => None,
                }
            }
            id[15] = part(&body).unwrap_or(id[15]);
            let raw = Content { id, time_ms: 1_800_000_000_123, body }.encode().unwrap();
            (name.to_owned(), json!(hex(&raw)))
        })
        .collect();
    let invite = Invite {
        secret: key(13),
        inviter: a.fingerprint(),
        day: 20_000,
        place: Place { number: 0, service: Some(at), mailbox: None },
    };
    let queues = Invite::queues(&invite.secret).unwrap();
    let envelope = vec![14; store::ENVELOPE];
    let word = |number, once, seen, was, now| Word { number, once: [once; 8], seen, was, now };
    let words = [word(2, 30, true, 0, 0), word(3, 31, false, 1, 24), word(3, 32, false, 24, 0)];
    let marks = seal_words(&read, [28; 12], &words).unwrap();
    let requests = [
        ("put", Request::Put { ticket: *mail.ticket, tok: token, envelope: envelope.clone() }),
        ("poll", Request::Poll { tok: token, ack: [17; 8], wait: 300 }),
        (
            "chunk_put",
            Request::ChunkPut {
                ticket: *mail.ticket,
                id: [18; 32],
                index: 127,
                count: 128,
                chunk: vec![19; store::CHUNK],
            },
        ),
        ("chunk_get", Request::ChunkGet { id: [18; 32], index: 127 }),
        ("chunk_drop", Request::ChunkDrop { id: [18; 32] }),
        (
            "fetch",
            Request::Fetch { pass, ack: [17; 8], wait: 300, blocked: vec![9, 10], born: [20; 8] },
        ),
        (
            "story_put",
            Request::StoryPut {
                ticket: ticket(&pass, OWNER).unwrap(),
                id: [18; 32],
                index: 127,
                count: 128,
                born: [20; 8],
                chunk: vec![19; store::CHUNK],
            },
        ),
        (
            "story_get",
            Request::StoryGet { owner: *pass.first_chunk().unwrap(), id: [18; 32], index: 127 },
        ),
        ("story_drop", Request::StoryDrop { ticket: ticket(&pass, OWNER).unwrap(), id: [18; 32] }),
        ("mark", Request::Mark { id: [18; 32], nonce: [28; 12], body: marks.clone() }),
    ];
    let requests: serde_json::Map<_, _> = requests
        .iter()
        .map(|(name, r)| {
            let raw = r.encode().unwrap();
            let sizes = [raw.len(), r.reply_size()];
            ((*name).to_owned(), json!({ "sha384": hex(&h384(&[&raw])[..]), "sizes": sizes }))
        })
        .collect();
    let file_key = Zeroizing::new([21; 32]);
    json!({
        "identity": {
            "seed": hex(&[1; 32]),
            "words": *Seed::from_bytes(&[1; 32]).words().unwrap(),
            "public": hex(a.public()),
            "fingerprint": hex(&a.fingerprint()[..]),
        },
        "safety_code": {
            "seeds": [hex(&[1; 32]), hex(&[2; 32])],
            "code": safety_code(&a.fingerprint(), &b.fingerprint()),
        },
        "queue": {
            "secret": hex(&[3; 32]), "service_seed": hex(&[4; 32]), "service": hex(&at),
            "token": hex(&token), "errand_key": hex(&errand[..]), "errand_hint": hex(&errand_hint),
        },
        "envelope": {
            "secret": hex(&[3; 32]), "salt": hex(&[16; 24]), "plain": hex(&plain),
            "sealed": hex(&queue.seal(plain.clone(), &[16; 24]).unwrap()),
        },
        "fragments": {
            "step": 1, "message": hex(&plain),
            "plain": fragments(1, &plain).unwrap().iter().map(|f| hex(f)).collect::<Vec<_>>(),
        },
        "letter": {
            "author": hex(&a.fingerprint()[..]), "id": hex(&to), "tag": hex(&tag),
        },
        "content": contents,
        "about": about,
        "names": names,
        "group": {
            "leader": hex(&a.fingerprint()[..]), "salt": hex(&[23; 8]), "id": hex(&group),
            "roster": hex(&roster), "roster_with_timer": hex(&fading_roster), "roster_hash": hex(&list[..]),
        },
        "channel": {
            "seed": hex(&[25; 32]), "fingerprint": hex(&print[..]), "service": hex(&log),
            "read": hex(&read[..]), "link": *channels::link(&log, &print, &read),
            "id": hex(&chunk_id(&read, &log).unwrap()),
            "posts": posts().iter().map(|p| hex(&p.encode().unwrap())).collect::<Vec<_>>(),
            "last_hash": hex(&channels::digest(&print, &posts()[2].encode().unwrap())[..]),
            "head": {
                "raw": hex(&head().encode().unwrap()), "version": head().version, "pins": head().pins,
                "tallies": head().tallies.iter().map(|t| json!([t.views, t.kinds])).collect::<Vec<_>>(),
            },
            "words": {
                "said": words.iter().map(|w| json!([w.number, hex(&w.once), w.seen, w.was, w.now]))
                    .collect::<Vec<_>>(),
                "nonce": hex(&[28; 12]), "sealed": hex(&marks),
            },
        },
        "invite": {
            "link": *invite.encode(),
            "queue_from_inviter": hex(&queues.from_inviter.secret()[..]),
            "queue_to_inviter": hex(&queues.to_inviter.secret()[..]),
        },
        "mailbox": {
            "key": hex(&box_key[..]), "until": 30_000, "megabytes": 50, "serial": 7, "writer": 9,
            "pass": hex(&pass), "ticket": hex(&mail.ticket[..]), "hint": hex(&hint(&mail.ticket)),
            "errand_key": hex(&errand_key(&mail.ticket).unwrap()[..]),
            "address": hex(&mail.at), "link": *encode_link("msgrbox:1:", Zeroizing::new([&mail.at[..], &pass].concat())),
        },
        // The file is 20,000 bytes of "07": two chunks, the second padded with zeros.
        "attachment": {
            "key": hex(&file_key[..]), "file": "07 × 20000", "index": 1, "service": hex(&at),
            "id": hex(&chunk_id(&file_key, &at).unwrap()),
            "mailbox_id": hex(&mailbox_chunk_id(&file_key, &mail.at, &mail.ticket).unwrap()),
            "sealed_hash": hex(&h384(&[&seal_chunk(&file_key, vec![7; 20_000 - 16_384], 1, 20_000).unwrap()])[..]),
        },
        "store": {
            "envelope": format!("0e × {}", store::ENVELOPE),
            "record_id": hex(&store::record_id(&envelope)),
            "chunk": format!("13 × {}", store::CHUNK), "chunk_id": hex(&[18; 32]), "index": 127, "count": 128,
            "ack": hex(&[17; 8]), "wait": 300, "blocked": [9, 10], "born": hex(&[20; 8]), "requests": requests,
            "owner_ticket": hex(&ticket(&pass, OWNER).unwrap()),
        },
    })
}

/// What every client must reject. Each entry is a correct sample with one error.
fn rejects() -> Value {
    let a = identity(1);
    let point = &a.public()[..97];
    let changed = |at: usize, to: &[u8], of: &[u8]| {
        let mut bad = of.to_vec();
        bad[at..at + to.len()].copy_from_slice(to);
        hex(&bad)
    };
    // The length of the data field comes after the type, id and time.
    let content = |kind: u8, data: &[u8]| {
        let head = [&[kind][..], &[0; 16], &[0; 8], &(data.len() as u16).to_be_bytes()].concat();
        let mut raw = [&head, data].concat();
        raw.resize(CONTENT, 0);
        raw
    };
    let media = |kind: u8| [&[kind][..], &[1; 92]].concat();
    let part = fragments(1, &[7; 100]).unwrap().remove(0);
    let post = posts().remove(1).encode().unwrap();
    let roster = |count: u8, members: &[[u8; 48]]| {
        let entry = |peer: &[u8; 48]| [&peer[..], &[0, 1, b'n']].concat();
        let head = [&[1; 32][..], &[0, 0, 0, 1], &[1, b'g'], &[count]].concat();
        [head, members.iter().flat_map(entry).collect()].concat()
    };
    json!({
        "ec_point": {
            "off_curve": changed(96, &[point[96] ^ 1], point),
            "hybrid_form": changed(0, &[6 + (point[96] & 1)], point),
            "x_not_reduced": changed(1, &[0xff; 48], point),
            "zero": hex(&[&[4][..], &[0; 96]].concat()),
        },
        "mlkem1024_ek": { "coefficient_4095": hex(&[&[0xff; 3][..], &[0; 1565]].concat()) },
        "content": {
            "part_outside": hex(&content(1, &[2, 2, b'a'])),
            "no_parts": hex(&content(1, &[0, 0, b'a'])),
            "too_many_parts": hex(&content(1, &[0, 17, b'a'])),
            "part_is_not_in_id": hex(&content(1, &[1, 2, b'a'])),
            "torn_receipt": hex(&content(2, &[1; 17])),
            "short_photo": hex(&content(3, &[1; 60])),
            "short_queue": hex(&content(6, &[1; 35])),
            "long_queue": hex(&content(6, &[1; 37])),
            "place_nowhere": hex(&content(5, &[0, 0, 0, 1, 0])),
            "place_unknown_way": hex(&content(5, &[&[0, 0, 0, 1, 4][..], &[1; 32]].concat())),
            "place_empty_ticket": hex(&content(5, &[&[0, 0, 0, 1, 2][..], &[1; 32], &[0; 48]].concat())),
            "place_short_mailbox": hex(&content(5, &[&[0, 0, 0, 1, 2][..], &[1; 79]].concat())),
            "length_outside": changed(25, &[0xff, 0xff], &content(4, &[])),
            "group_text_part_outside": hex(&content(8, &[&[1; 84][..], &[1, 2, 2, b'a']].concat())),
            "group_short_head": hex(&content(8, &[1; 80])),
            "group_long_leave": hex(&content(9, &[&[3][..], &[1; 49]].concat())),
            "fading_at_once": hex(&content(10, &[0, 0, 0, 0, 1, 0, 1, b'a'])),
            "fading_part_outside": hex(&content(10, &[0, 0, 0, 9, 1, 2, 2, b'a'])),
            "short_timer": hex(&content(11, &[1; 7])),
            "long_timer": hex(&content(11, &[1; 9])),
            "reaction_with_words": hex(&content(12, &[&[0; 16][..], b"ok"].concat())),
            "reaction_turned": hex(&content(12, &[&[0; 16][..], "👍\u{202e}".as_bytes()].concat())),
            "reaction_a_letter": hex(&content(12, &[&[0; 16][..], "ⓐ".as_bytes()].concat())),
            "list_part_outside": hex(&content(21, &[2, 2, b'a'])),
            "short_ticks": hex(&content(22, &[1; 19])),
            "pin_not_told": hex(&content(23, &[&[0; 16][..], &[2]].concat())),
            "sticker_with_words": hex(&content(24, &[&[0, 1][..], b"ok"].concat())),
            "sticker_without_emoji": hex(&content(24, &[0, 1])),
            "sticker_once": hex(&content(3, &media(7 | 0x80))),
            "sticker_of_no_weight": hex(&content(3, &media(7))),
            "set_of_nothing": hex(&content(3, &media(8))),
            "story_once": hex(&content(17, &media(1 | 0x80))),
            "story_voice": hex(&content(17, &media(2))),
            "story_file": hex(&content(17, &media(5))),
            "short_story": hex(&content(17, &media(1)[..92])),
            "long_story": hex(&content(17, &[&media(1)[..], &[0]].concat())),
            "short_watched": hex(&content(18, &[1; 15])),
            "long_watched": hex(&content(18, &[1; 17])),
            "answer_part_outside": hex(&content(19, &[&[1; 16][..], &[1, 2, 2, b'a']].concat())),
            "profile_torn": hex(&content(20, &[&[0; 8][..], &[0, 9], b"ab"].concat())),
            "profile_not_text": hex(&content(20, &[&[0; 8][..], &[0, 1, 0xff]].concat())),
            "profile_name_torn": hex(&content(20, &[&[0; 8][..], &[0, 0, 3], b"ab"].concat())),
            "profile_name_not_text": hex(&content(20, &[&[0; 8][..], &[0, 0, 1, 0xff]].concat())),
            "profile_voice": hex(&content(20, &[&[0; 8][..], &[0, 0, 0], &media(2)].concat())),
            "profile_photo_once": hex(&content(20, &[&[0; 8][..], &[0, 0, 0], &media(1 | 0x80)].concat())),
            "group_empty_name": hex(&content(9, &[&[1][..], &[1; 48], &[0]].concat())),
            "group_turned_name": hex(&content(9, &[&[1][..], &[1; 48], &[4], "a\u{202e}".as_bytes()].concat())),
        },
        "roster": {
            "twice": hex(&roster(2, &[[1; 48], [1; 48]])),
            "out_of_order": hex(&roster(2, &[[2; 48], [1; 48]])),
            "nobody": hex(&roster(0, &[])),
            "too_many": hex(&roster(65, &(0..65).map(|n| [n; 48]).collect::<Vec<_>>())),
            "torn": hex(&roster(2, &[[1; 48]])),
            "torn_record": hex(&[roster(1, &[[1; 48]]), vec![1, 4, 0, 1]].concat()),
        },
        "post": {
            "torn": hex(&post[..post.len() - 1]),
            "empty_name": changed(61, &[0], &post),
            "turned_name": changed(62, "\u{202e}a".as_bytes(), &post),
        },
        "fragment": {
            "number_outside": changed(10, &[1], &part),
            "nine_parts": changed(11, &[9], &part),
            "length_outside": changed(12, &[0xff, 0xff], &part),
        },
    })
}

fn check_rejects(all: &Value) {
    let each = |name: &str, accepts: &dyn Fn(Vec<u8>) -> bool| {
        for (what, raw) in all[name].as_object().unwrap() {
            assert!(!accepts(unhex(raw)), "{name}.{what} accepted");
        }
    };
    let own = EcSecret::generate().unwrap();
    each("ec_point", &|b| own.agree(&Bytes(b.try_into().unwrap())).is_ok());
    each("mlkem1024_ek", &|b| encapsulate(&b).is_ok());
    each("content", &|b| Content::decode(&b).is_ok());
    each("roster", &|b| Roster::decode(&b).is_ok());
    each("post", &|b| Post::decode(&b).is_ok());
    each("fragment", &|b| parse_fragment(&b).is_ok());
}

/// A real exchange with random keys.
fn record() -> Value {
    let (a, b, s) = (identity(1), identity(2), key(13));
    let own = Prekey::inviter(&a, NOW).unwrap();
    let (msg2, pending) = respond(&b, &s, &a.fingerprint(), &own.public, NOW).unwrap();
    let (msg3, at_a) = accept(&a, &s, &own, &msg2, NOW).unwrap();
    let at_b = finish(&pending, &msg3).unwrap();

    // The invitee speaks first. Then losses and reordering in both directions.
    let (mut alice, mut bob) = (at_b.ratchet.clone(), at_a.ratchet.clone());
    let mut steps = Vec::new();
    for round in 0..8u8 {
        let (from, to) =
            if round % 2 == 0 { (&mut alice, &mut bob) } else { (&mut bob, &mut alice) };
        let sent: Vec<_> = (0..3u8)
            .map(|i| {
                let (salt, content) = ([round * 3 + i; 24], [round * 16 + i; CONTENT]);
                (salt, content, from.encrypt(&content, &salt).unwrap())
            })
            .collect();
        // The second arrives before the first, the third is lost.
        for (salt, content, plain) in [&sent[1], &sent[0]] {
            steps.push(json!({
                "receiver_before": state(to), "salt": hex(salt), "message": hex(plain),
                "content": hex(content),
            }));
            to.decrypt(plain, salt).unwrap();
        }
    }
    // A request carried by a stranger, and the answer to it.
    let (errand, hint) = Queue::new(key(3)).errand(&onion(&key(4))).unwrap();
    let request = Request::ChunkGet { id: [18; 32], index: 3 };
    let (sealed, nonce) = seal_request(&errand, hint, &request, NOW).unwrap();
    let response = Response::Record(vec![19; store::CHUNK]);
    let reply = seal_reply(&errand, &nonce, request.reply_size(), &response).unwrap();
    // A channel: page zero with the head and the pages of the last two posts.
    let (owner, read, posts) =
        (channels::owner(&key(25)).unwrap(), channels::reading(&key(25)).unwrap(), posts());
    let signed = |i: usize| sign(&owner, &posts[i]).unwrap().0;
    let head = sign_head(&owner, &head()).unwrap();
    json!({
        "channel": {
            "seed": hex(&key(25)[..]),
            "page_0": hex(&seal_page(&read, 0, head, [26; 12]).unwrap()),
            "page_2": hex(&seal_page(&read, 2, signed(1), [27; 12]).unwrap()),
            "page_3": hex(&seal_page(&read, 3, signed(2), [29; 12]).unwrap()),
        },
        "handshake": {
            "inviter_seed": hex(&[1; 32]), "invitee_seed": hex(&[2; 32]), "time": NOW,
            "secret": hex(&s[..]), "inviter_prekey": state(&own), "invitee_pending": state(&pending),
            "message1": hex(&own.public), "message2": hex(&msg2), "message3": hex(&msg3),
            "queue_to_inviter": hex(&at_b.send.secret()[..]),
            "queue_to_invitee": hex(&at_b.recv.secret()[..]), "renew": hex(&at_b.renew[..]),
        },
        "ratchet": steps,
        "errand": {
            "key": hex(&errand[..]), "hint": hex(&hint), "nonce": hex(&nonce), "time": NOW,
            "request": hex(&request.encode().unwrap()), "frame": hex(&sealed.encode().unwrap()),
            "reply": hex(&reply), "chunk": format!("13 × {}", store::CHUNK),
        },
    })
}

#[test]
fn protocol_vectors() {
    if std::env::var_os("MSGR_WRITE_VECTORS").is_some() {
        let all = json!({
            "protocol": 2, "fixed": fixed(), "rejected": rejects(), "recorded": record()
        });
        std::fs::write(FILE, serde_json::to_string_pretty(&all).unwrap() + "\n").unwrap();
    }
    let all: Value = serde_json::from_str(&std::fs::read_to_string(FILE).unwrap()).unwrap();
    for (name, value) in fixed().as_object().unwrap() {
        assert!(all["fixed"][name] == *value, "vector {name} differs: the protocol changed");
    }

    assert!(all["rejected"] == rejects());
    check_rejects(&all["rejected"]);

    let h = &all["recorded"]["handshake"];
    let (a, b, s) = (identity(1), identity(2), key(13));
    let own: Prekey = restore(&h["inviter_prekey"]);
    let (m1, m2, m3) = (unhex(&h["message1"]), unhex(&h["message2"]), unhex(&h["message3"]));
    assert_eq!(own.public, m1);
    respond(&b, &s, &a.fingerprint(), &m1, NOW).unwrap();
    let (_, at_a) = accept(&a, &s, &own, &m2, NOW).unwrap();
    assert_eq!(at_a.peer, b.fingerprint());
    let at_b: Session = finish(&restore::<Pending>(&h["invitee_pending"]), &m3).unwrap();
    assert_eq!(at_b.peer, a.fingerprint());
    assert_eq!(at_b.send.secret().to_vec(), unhex(&h["queue_to_inviter"]));
    assert_eq!(at_b.recv.secret().to_vec(), unhex(&h["queue_to_invitee"]));
    assert_eq!(at_b.renew.to_vec(), unhex(&h["renew"]));

    let steps = all["recorded"]["ratchet"].as_array().unwrap();
    assert_eq!(steps.len(), 16);
    for step in steps {
        let mut receiver: Ratchet = restore(&step["receiver_before"]);
        let salt = unhex(&step["salt"]).try_into().unwrap();
        let got = receiver.decrypt(&unhex(&step["message"]), &salt).unwrap();
        assert!(got.to_vec() == unhex(&step["content"]));
    }

    let v = &all["recorded"]["channel"];
    let (print, read) =
        (channels::owner(&key(25)).unwrap().fingerprint(), channels::reading(&key(25)).unwrap());
    let (public, got) = open_head(&read, &print, &unhex(&v["page_0"])).unwrap();
    let (post, digest) = open_page(&read, &public, 2, &unhex(&v["page_2"])).unwrap();
    let (last, hash) = open_page(&read, &public, 3, &unhex(&v["page_3"])).unwrap();
    assert!(last == posts()[2] && post == posts()[1] && last.prev == digest);
    assert!(got == head() && got.hash == hash);

    let v = &all["recorded"]["errand"];
    let (key, frame) =
        (unhex(&v["key"]).try_into().map(Zeroizing::new).unwrap(), unhex(&v["frame"]));
    let Request::Sealed { hint, nonce, body } = Request::decode(&frame).unwrap() else { panic!() };
    assert_eq!((hint.to_vec(), nonce.to_vec()), (unhex(&v["hint"]), unhex(&v["nonce"])));
    let request = open_request(&key, &hint, &nonce, &body, NOW).unwrap();
    assert_eq!(request.encode().unwrap()[..], unhex(&v["request"]));
    let reply = open_reply(&key, &nonce, &unhex(&v["reply"])).unwrap();
    assert_eq!(reply, Response::Record(vec![19; store::CHUNK]));
}
