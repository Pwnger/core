//! One file for all targets: the program name says which one to check.
//! Where data is closed by a cipher or a signature, the target closes it itself: otherwise the parser cannot be reached.
#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use msgr_core::channels::{Head, Post, open_head, seal_page};
use msgr_core::client::{Client, Options};
use msgr_core::content::{Body, Content, MediaKind, Roster};
use msgr_core::echoes::parse_words;
use msgr_core::envelope::{Assembly, parse_fragment};
use msgr_core::handshake::{Pending, Prekey, accept, finish, respond};
use msgr_core::identity::{Identity, Seed};
use msgr_core::invite::Invite;
use msgr_core::model::Checklist;
use msgr_core::ratchet::Ratchet;
use msgr_core::styled::{Styled, links};
use msgr_core::{lan, media, offline};
use msgr_net::crypto::{Bytes, Digest, EcSecret, Key, expand, seal};
use msgr_net::link::{open_reply, open_request};
use msgr_translate::Detector;
use msgr_net::pass::{Terms, by_hint, check_pass, check_ticket, issue, ticket};
use msgr_net::store::{LARGE, Request, Response, SMALL};
use msgr_net::text::encode_link;
use msgr_net::tor::parse_bridges;
use zeroize::Zeroizing;

type Target = fn(&[u8]);

static TARGET: LazyLock<Target> = LazyLock::new(|| {
    let exe = std::env::current_exe().unwrap();
    match exe.file_name().and_then(|n| n.to_str()).unwrap() {
        "store_request" => store_request,
        "store_response" => store_response,
        "sealed" => sealed,
        "pass" => pass,
        "bridges" => bridges,
        "invite" => invite,
        "content" => content,
        "roster" => roster,
        "post" => post,
        "fragment" => fragment,
        "ratchet" => ratchet,
        "handshake" => handshake,
        "offline" => offline_records,
        "photo" => photo,
        "sticker" => sticker,
        "pack" => pack,
        "voice" => voice,
        "beacon" => beacon,
        "hpke" => hpke,
        "nearby" => nearby,
        "styled" => styled,
        "guess" => guess,
        other => panic!("no target {other}"),
    }
});

fuzz_target!(|data: &[u8]| TARGET(data));

/// The language of a letter is one of the list, whatever is written in it.
fn guess(d: &[u8]) {
    static DETECTOR: LazyLock<Detector> = LazyLock::new(|| {
        let folder = std::env::var("MSGR_MODELS").expect("tools/fuzz.sh says where the detector is");
        let file = std::fs::read(format!("{folder}/enen.detector")).expect("no detector");
        let codes = ["ar", "cs", "de", "en", "gl", "nb", "ru", "zh-Hans", "zh-Hant"];
        Detector::open(&file, codes.map(String::from).into()).expect("not a detector")
    });
    let text = String::from_utf8_lossy(d);
    for (usual, here) in [(Some("cs"), &["ru", "en", "cs"][..]), (None, &["en"]), (None, &[])] {
        DETECTOR.guess(&text, here, usual);
    }
    let parts: Vec<String> = text.split('\0').map(String::from).collect();
    DETECTOR.common(&parts, &["en", "ru"]);
}

/// A text and the links in it: every client cuts the text at these places.
fn styled(d: &[u8]) {
    let text = String::from_utf8_lossy(d);
    let one = Styled::read(&text);
    let plain = one.plain();
    assert!(plain.chars().all(|c| !c.is_control() || c == '\n' || c == '\t'));
    assert_eq!(Styled::new(&plain, &one.runs()), one);
    assert_eq!(one.trim().plain(), plain.trim());
    assert_eq!(one.veiled().chars().count(), plain.chars().count());
    assert!(one.head().is_none_or(|head| plain.starts_with(&head.plain()) && head != one));
    // Whatever is typed, only asterisks go.
    let words = |t: &str| t.chars().filter(|c| *c != '*').collect::<String>();
    assert_eq!(words(&one.hide_marked().plain()), words(&plain));
    // Everybody has to see the same points under the same numbers.
    if let Some(list) = Checklist::read(&text) {
        assert!((1..=32).contains(&list.points.len()));
        assert_eq!(Checklist::read(&list.lines()).as_ref(), Some(&list));
    }
    let mut before = 0;
    for link in links(&plain) {
        assert!(before <= link.start && !plain[link.start..link.end].is_empty());
        assert!(link.address.is_ascii() && (link.own || link.address.starts_with("http")));
        before = link.end;
    }
}

fn store_request(d: &[u8]) {
    if let Ok(q) = Request::decode(d) {
        // Parsing and writing are inverses of each other.
        assert_eq!(Request::decode(&q.encode().unwrap()).unwrap(), q);
    }
}

fn store_response(d: &[u8]) {
    for size in [SMALL, LARGE] {
        let mut full = d.to_vec();
        full.resize(size, 0);
        let _ = Response::decode(d, size);
        if let Ok(a) = Response::decode(&full, size) {
            assert_eq!(Response::decode(&a.encode(size).unwrap(), size).unwrap(), a);
        }
    }
}

/// A request and a reply carried by an outsider: both raw and correctly sealed, but with any content.
fn sealed(d: &[u8]) {
    let (key, hint, nonce): (Key, _, _) = (Zeroizing::new([1; 32]), [2; 48], [3; 12]);
    assert!(open_request(&key, &hint, &nonce, d, 0).is_err());
    assert!(open_reply(&key, &nonce, d).is_err());
    // The time is right: everything behind it gets parsed.
    let raw = [&[0; 4], d].concat();
    let _ = open_request(&key, &hint, &nonce, &seal(&key, nonce, &hint, raw).unwrap(), 0);
    let reply = expand(&key[..], &[b"msgr/v2/errand/reply", &nonce]).unwrap();
    let raw = [&[4; 12][..], &seal(&reply, [4; 12], &[], d.to_vec()).unwrap()].concat();
    let _ = open_reply(&key, &nonce, &raw);
}

/// Passes and tickets of a mailbox: only what was issued is valid, spoiled in even one bit it is not.
fn pass(d: &[u8]) {
    let key: Key = Zeroizing::new([1; 32]);
    let good = issue(&key, Terms { until: 9, megabytes: 1, serial: 2 }).unwrap();
    let mut raw = [0; 48];
    raw.iter_mut().zip(d).for_each(|(o, b)| *o = *b);
    let _ = by_hint(&key, &raw, 5);
    for (valid, check) in [
        (good, check_pass as fn(&Key, &[u8; 48], u32) -> msgr_net::Result<Terms>),
        (ticket(&good, 3).unwrap(), |k, t, day| check_ticket(k, t, day).map(|(terms, _)| terms)),
    ] {
        let mut bad = valid;
        bad.iter_mut().zip(d).for_each(|(o, b)| *o ^= b);
        assert_eq!(check(&key, &bad, 5).is_ok(), bad == valid);
        assert!(check(&key, &valid, 10).is_err(), "expired");
    }
}

fn bridges(d: &[u8]) {
    if let Ok(text) = std::str::from_utf8(d) {
        let _ = parse_bridges(text);
    }
}

fn invite(d: &[u8]) {
    let _ = std::str::from_utf8(d).map(|t| Invite::parse(t, 100));
    let link = encode_link("msgr:2:", Zeroizing::new(d.to_vec()));
    if let Ok(i) = Invite::parse(&link, 100) {
        assert_eq!(i.encode(), link);
    }
}

fn content(d: &[u8]) {
    let _ = Content::decode(d);
    let mut full = d.to_vec();
    full.resize(msgr_core::content::CONTENT, 0);
    if let Ok(c) = Content::decode(&full) {
        let _ = c.encode();
    }
}

fn roster(d: &[u8]) {
    if let Ok(list) = Roster::decode(d) {
        assert!(Roster::decode(&list.encode()).unwrap() == list);
    }
}

/// What comes from a channel and its readers: a record by itself and on a page closed with the right key but without a right
/// signature, a head, the words of a reader.
fn post(d: &[u8]) {
    static OWNER: LazyLock<Identity> =
        LazyLock::new(|| Identity::from_seed(&Seed::from_bytes(&[1; 32])).unwrap());
    if let Ok((post, len)) = Post::decode(d)
        && post.body != Body::Unknown
    {
        let again = post.encode().unwrap();
        // The name of a file is cleaned on the way in, so such a post may come out shorter, but only once.
        if !matches!(&post.body, Body::Media(m) if m.kind == MediaKind::File) {
            assert_eq!(again, d[..len]);
        }
        assert_eq!(Post::decode(&again).unwrap().0.encode().unwrap(), again);
    }
    if let Ok((head, _)) = Head::decode(d) {
        assert!(head.first() >= 1 && Head::decode(&head.encode().unwrap()).unwrap().0 == head);
    }
    if let Ok(words) = parse_words(d) {
        assert!(words.iter().all(|w| w.was <= 24 && w.now <= 24));
    }
    let read: Key = Zeroizing::new([2; 32]);
    let plain = [&OWNER.public()[..], &[0; 4723], d].concat();
    if let Ok(page) = seal_page(&read, 0, plain, [3; 12]) {
        assert!(open_head(&read, &OWNER.fingerprint(), &page).is_err());
    }
    assert!(open_head(&read, &OWNER.fingerprint(), d).is_err());
}

fn fragment(d: &[u8]) {
    let mut parts = Assembly::default();
    for piece in d.chunks(200) {
        let mut plain = piece.to_vec();
        plain.resize(msgr_core::envelope::PLAIN, 0);
        if let Ok(f) = parse_fragment(&plain) {
            let _ = parts.add(f);
        }
    }
}

fn ratchet(d: &[u8]) {
    static PAIR: LazyLock<(Ratchet, Ratchet)> = LazyLock::new(|| {
        let sk = expand(&[1; 32], &[b"sk"]).unwrap();
        let own = EcSecret::generate().unwrap();
        let alice = Ratchet::alice(&sk, Bytes([2; 48]), own.public().unwrap()).unwrap();
        (alice, Ratchet::bob(&sk, Bytes([2; 48]), &own).unwrap())
    });
    let (mut alice, mut bob) = PAIR.clone();
    let salt = [5; 24];
    // A spoiled real packet: the fuzzer bytes are laid over the header.
    let good = alice.encrypt(&[7; msgr_core::content::CONTENT], &salt).unwrap();
    let mut bad = good.clone();
    bad.iter_mut().zip(d).for_each(|(b, x)| *b ^= x);
    let changed = bad != good;
    assert_eq!(bob.decrypt(&bad, &salt).is_err(), changed);
    // A refusal must not move the state.
    if changed {
        bob.decrypt(&good, &salt).unwrap();
    }
}

fn handshake(d: &[u8]) {
    struct Setup {
        id: Identity,
        own: Prekey,
        pending: Pending,
        peer: Digest,
    }
    static S: LazyLock<Setup> = LazyLock::new(|| {
        let id = Identity::from_seed(&Seed::generate().unwrap()).unwrap();
        let other = Identity::from_seed(&Seed::generate().unwrap()).unwrap();
        let own = Prekey::inviter(&other, 100).unwrap();
        let s = Zeroizing::new([9; 32]);
        let (_, pending) = respond(&id, &s, &other.fingerprint(), &own.public, 100).unwrap();
        Setup { peer: other.fingerprint(), id, own, pending }
    });
    let s = Zeroizing::new([9; 32]);
    // Both raw bytes and a real prekey spoiled by these bytes.
    let mut bad = S.own.public.clone();
    bad.iter_mut().zip(d).for_each(|(b, x)| *b ^= x);
    let changed = bad != S.own.public;
    assert_eq!(respond(&S.id, &s, &S.peer, &bad, 100).is_err(), changed);
    assert!(respond(&S.id, &s, &S.peer, d, 100).is_err());
    assert!(accept(&S.id, &s, &S.own, d, 100).is_err());
    assert!(finish(&S.pending, d).is_err());
}

fn offline_records(d: &[u8]) {
    let _ = offline::parse_bundle(d);
    let _ = offline::parse_records(d);
}

fn photo(d: &[u8]) {
    let open = media::open_photo(d);
    if let Ok(p) = &open {
        assert_eq!(p.rgba.len(), p.width as usize * p.height as usize * 4);
    }
    // What is taken for the photo of a person has to be drawn afterwards.
    assert!(!media::is_face(d) || open.is_ok_and(|p| (p.width, p.height) == (512, 512)));
}

/// With a right length and weight: otherwise hardly anything would get past them. Whatever passes the check, the decoder must
/// not panic, though that would be caught.
fn sticker(d: &[u8]) {
    use msgr_pack::{Player, WEIGHTS, check};
    let mut file = d.to_vec();
    let Some(weight) = WEIGHTS.into_iter().find(|w| file.len() <= *w) else { return };
    let len = (file.len() as u32).saturating_sub(8).to_le_bytes();
    if let Some(place) = file.get_mut(4..8) {
        place.copy_from_slice(&len);
    }
    file.resize(weight, 0);
    let Some(kind) = check(&file) else { return };
    if let Some(mut player) = Player::open(file, kind, false) {
        while let Some(frame) = player.next(320) {
            assert_eq!(frame.rgba.len(), frame.width as usize * frame.height as usize * 4);
        }
    }
}

/// The table of a set. For the same contents there is only one: written anew it is the same.
fn pack(d: &[u8]) {
    use msgr_pack::{HEAD, MOST, Set};
    let mut head = d.to_vec();
    head.resize(HEAD, 0);
    // Whole files are read by the same function and then by that of `sticker`.
    let _ = Set::read(d);
    let Some(set) = Set::table(&head) else { return };
    let mut again = b"pwngerStick\x01".to_vec();
    let text = |out: &mut Vec<u8>, text: &str| {
        out.push(text.len() as u8);
        out.extend_from_slice(text.as_bytes());
    };
    again.push(set.stickers.len() as u8);
    text(&mut again, &set.name);
    for (n, sticker) in set.stickers.iter().enumerate() {
        let place = set.place(n).unwrap();
        assert!(place.end <= MOST);
        again.push((place.len() >> 16) as u8);
        text(&mut again, &sticker.word);
        again.push(sticker.emoji.len() as u8);
        sticker.emoji.iter().for_each(|e| text(&mut again, e));
    }
    again.resize(HEAD, 0);
    assert!(again == head);
}

fn voice(d: &[u8]) {
    let _ = media::decode_voice(d);
}

/// What a stranger nearby sends before anything is agreed: a public key, or a sealed answer to ours.
fn hpke(d: &[u8]) {
    use msgr_net::hpke::{ENC, PK, Secret, open, seal};
    static OURS: LazyLock<Secret> = LazyLock::new(|| Secret::generate().unwrap());
    let _ = seal(d, b"", &[], Vec::new());
    let _ = open(&OURS, b"", &[], d);
    let public = OURS.public();
    let (good, _) = seal(&public, b"", &[], Vec::new()).unwrap();
    let mix = |good: &[u8]| {
        let mut bad = good.to_vec();
        bad.iter_mut().zip(d).for_each(|(o, b)| *o ^= b);
        bad
    };
    let _ = seal(&mix(&public)[..PK], b"", &[], Vec::new());
    let bad = mix(&good);
    assert_eq!(bad.len(), ENC + 16);
    assert_eq!(open(&OURS, b"", &[], &bad).is_ok(), bad == good);
}

/// Lists and letters of a neighbour, after the greeting.
fn nearby(d: &[u8]) {
    static US: LazyLock<Client> = LazyLock::new(|| {
        let dir = std::env::temp_dir().join(format!("msgr-fuzz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let seed = Seed::from_bytes(&[1; 32]);
        Client::create(&dir.join("db"), "password", &seed, Options::default()).unwrap()
    });
    offline::overhear(&US, d);
}

fn beacon(d: &[u8]) {
    let _ = lan::parse(d);
}
