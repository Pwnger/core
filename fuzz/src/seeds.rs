//! Valid samples the fuzzer starts from: `cargo +nightly run --bin seeds` in the fuzz folder.

use std::path::Path;

use msgr_core::channels::{Head, Post};
use msgr_core::content::{Affair, Body, Content, Entry, Media, MediaKind, Profile, Roster};
use msgr_core::envelope::fragments;
use msgr_core::media::{encode_voice, prepare_face, prepare_photo};
use msgr_core::model::{KINDS, MailTo, Place, Spot, Sticker, Tally};
use msgr_net::crypto::Bytes;
use msgr_net::store::{CHUNK, ENVELOPE, MARKS, Request, SEALED, SMALL};
use zeroize::Zeroizing;

fn save(target: &str, name: &str, data: &[u8]) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus").join(target);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), data).unwrap();
}

fn main() {
    let (tok, ticket, id, ack) = ([1; 32], [2; 48], [3; 32], [4; 8]);
    let requests = [
        ("put", Request::Put { tok, ticket, envelope: vec![3; ENVELOPE] }),
        ("poll", Request::Poll { tok, ack, wait: 300 }),
        ("cput", Request::ChunkPut { ticket, id, index: 1, count: 2, chunk: vec![5; CHUNK] }),
        ("cget", Request::ChunkGet { id, index: 1 }),
        ("cdrop", Request::ChunkDrop { id }),
        (
            "fetch",
            Request::Fetch { pass: [6; 48], ack, wait: 300, blocked: vec![1, 2], born: [0; 8] },
        ),
        (
            "sput",
            Request::StoryPut {
                ticket,
                id,
                index: 1,
                count: 2,
                born: [6; 8],
                chunk: vec![5; CHUNK],
            },
        ),
        ("sget", Request::StoryGet { owner: [2; 16], id, index: 1 }),
        ("sdrop", Request::StoryDrop { ticket, id }),
        ("mark", Request::Mark { id, nonce: [8; 12], body: vec![9; MARKS] }),
        ("sealed", Request::Sealed { hint: [7; 48], nonce: [8; 12], body: vec![9; SMALL + 16] }),
    ];
    for (name, request) in requests {
        save("store_request", name, &request.encode().unwrap());
        save("sealed", name, &request.encode().unwrap());
    }
    save("store_response", "empty", &[0, 0]);
    save("store_response", "record", &[1, 9, 9]);
    save("store_response", "born", &[3, 1, 2, 3, 4, 5, 6, 7, 8]);
    for at in [0, 5, 15, 16, 24, 47] {
        let mut mask = [0; 48];
        mask[at] = 1;
        save("pass", &at.to_string(), &mask);
    }
    let print = "0123456789012345678901234567890123456789";
    save(
        "bridges",
        "plain",
        format!("192.0.2.1:443 {print}\nbridge [2001:db8::1]:9 {print}").as_bytes(),
    );
    save("bridges", "obfs4", format!("obfs4 192.0.2.1:443 {print} cert=abc iat-mode=0").as_bytes());
    save(
        "bridges",
        "qr",
        format!("['obfs4 192.0.2.1:443 {print} cert=abc iat-mode=0']").as_bytes(),
    );

    let mail = MailTo { at: [6; 32], ticket: Zeroizing::new(ticket) };
    let place = Place { number: 1, service: Some([5; 32]), mailbox: Some(mail) };
    let head = [&[2][..], &[8; 32], &[7; 48], &100u32.to_be_bytes()].concat();
    let first = Place { number: 0, ..place.clone() };
    save("invite", "one", &[&head[..], &first.encode()].concat());

    let media = Media {
        kind: MediaKind::Photo,
        once: true,
        key: Zeroizing::new([1; 32]),
        size: 1000,
        hash: Bytes([2; 48]),
        duration_ms: 0,
        width: 9,
        height: 9,
        name: String::new(),
    };
    let entry = |n, name: &str| Entry { peer: Bytes([n; 48]), leader: n == 1, name: name.into() };
    let members = vec![entry(1, "Анна"), entry(2, "Bob")];
    let list =
        Roster { group: [1; 32], epoch: 3, name: "Поход".into(), members, timer: 60 }.encode();
    save("roster", "two", &list);
    let text = Body::Text { part: 0, parts: 1, bytes: "привет".into() };
    let (seat, peer) = ([4; 16], Bytes([2; 48]));
    let affair = |a| Body::Affair([1; 32], a);
    let photo = Media { once: false, ..media.clone() };
    let (about, name) = ("Вверх".to_owned(), "Анна".to_owned());
    let said =
        |photo| Profile { number: 1, since: 2, about: about.clone(), name: name.clone(), photo };
    let answer = |reaction| Body::Answer { story: [3; 16], reaction, body: Box::new(text.clone()) };
    let bodies = [
        Body::Story(photo.clone()),
        Body::Watched([3; 16]),
        answer(false),
        answer(true),
        Body::Profile(said(Some(photo))),
        Body::Profile(said(None)),
        Body::Text { part: 0, parts: 1, bytes: "привет".into() },
        Body::Received(vec![[1; 16], [2; 16]]),
        Body::Media(media),
        Body::Place(place),
        Body::Queue { number: 1, secret: Zeroizing::new([3; 32]) },
        Body::Group {
            group: [1; 32],
            epoch: 3,
            list: Bytes([9; 48]),
            body: Box::new(text.clone()),
        },
        affair(Affair::Invite { seat, name: "Поход".into() }),
        affair(Affair::Accept { seat, name: "Bob".into() }),
        affair(Affair::Leave { seat }),
        affair(Affair::Introduce { peer, invite: vec![2; 90].into() }),
        Body::Roster { part: 0, parts: 1, bytes: list },
        Body::Fading {
            seconds: 60,
            body: Box::new(Body::Text { part: 0, parts: 1, bytes: "привет".into() }),
        },
        Body::Timer { number: 1, seconds: 60 },
        Body::Spot(Spot { lat: 1, lon: -1, accuracy: 9 }),
        Body::Reaction { to: [0; 16], emoji: "👍".into() },
        Body::Sticker(Sticker { set: 1, number: 2, emoji: "👍🏽".into() }),
        Body::List { part: 0, parts: 1, bytes: "Поход\nпалатка\nспички".into() },
        Body::Ticks { to: [0; 16], marks: 3 },
        Body::Pin { to: [0; 16], on: true },
    ];
    for (i, body) in bodies.into_iter().enumerate() {
        // The last byte of the id is the part number.
        let mut id = [i as u8; 16];
        id[15] = 0;
        let raw = Content { id, time_ms: 5, body }.encode().unwrap();
        save("content", &i.to_string(), &raw);
    }
    let post =
        |body| Post {
            number: 2, prev: Bytes([3; 48]), time_ms: 5, name: "Вести".into(), body
        };
    save(
        "post",
        "text",
        &post(Body::Text { part: 0, parts: 1, bytes: "привет".into() }).encode().unwrap(),
    );
    save("post", "first", &post(Body::Unknown).encode().unwrap());
    let tallies = vec![Tally { views: 9, kinds: [3; KINDS] }, Tally::default(), Tally::default()];
    let (hash, pins) = (Bytes([3; 48]), vec![1, 2]);
    let head = Head { version: 5, last: 3, hash, reactions: true, pins, tallies };
    save("post", "head", &head.encode().unwrap());
    save("post", "words", &[1, 0, 0, 0, 2, 7, 7, 7, 7, 7, 7, 7, 7, 1, 0, 0]);
    save("fragment", "first", &fragments(1, &[5; 3000]).unwrap()[0][..200]);
    for i in [0, 1, 40, 80] {
        let mut mask = vec![0; 100];
        mask[i] = 1;
        save("ratchet", &i.to_string(), &mask);
        save("handshake", &i.to_string(), &mask);
    }
    save("offline", "bundle", &[&b"MSGRB1\0\0\0\x01\x01"[..], &[4; ENVELOPE]].concat());
    save("offline", "records", &[&[1][..], &[4; ENVELOPE], &[3], &[5; CHUNK]].concat());
    // An errand of class S and the reply to it.
    let (ask, reply) = (32 + SEALED + SMALL + 16, 16 + 12 + SMALL + 16);
    save("offline", "errand", &[&[4][..], &vec![4; ask], &[6], &vec![5; reply]].concat());

    let picture = image::DynamicImage::new_rgb8(24, 16);
    for (name, format) in [("png", image::ImageFormat::Png), ("webp", image::ImageFormat::WebP)] {
        let mut raw = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut raw, format).unwrap();
        save("photo", name, raw.get_ref());
        save("photo", "jpeg", &prepare_photo(raw.get_ref()).unwrap().0);
    }
    let mut raw = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut raw, image::ImageFormat::Png).unwrap();
    save("photo", "face", &prepare_face(raw.get_ref()).unwrap());
    let ball = |x: u32| {
        image::RgbaImage::from_fn(64, 64, |a, b| {
            let inside = a.abs_diff(x).pow(2) + b.abs_diff(30).pow(2) < 200;
            image::Rgba([a as u8 * 3, b as u8, 90, if inside { 255 } else { a as u8 }])
        })
    };
    let mut gif = Vec::new();
    let mut frames = image::codecs::gif::GifEncoder::new(&mut gif);
    frames.encode_frames((0..3).map(|n| image::Frame::new(ball(20 + 8 * n)))).unwrap();
    drop(frames);
    let mut still = std::io::Cursor::new(Vec::new());
    image::DynamicImage::from(ball(30)).write_to(&mut still, image::ImageFormat::Png).unwrap();
    for (name, raw) in [("moving", &gif), ("still", still.get_ref())] {
        let (file, _) = msgr_pack::prepare(raw).unwrap();
        let named = |word: &str, emoji: &str| msgr_pack::Sticker {
            word: word.into(),
            emoji: emoji.split(' ').map(Into::into).collect(),
        };
        let all = [(named("Hi", "👋 😊"), file.clone()), (named("So tired", "😴"), file.clone())];
        let set = msgr_pack::Set::write("Black cat", &all).unwrap();
        save("pack", name, &set[..120]);
        // The length without what fills it up.
        let len = u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize + 8;
        save("sticker", name, &file[..len]);
    }
    save("voice", "tone", &encode_voice(&[1000; 1600]).unwrap().0);
    save("beacon", "one", b"MSGRL1abcdefgh\x12\x34");
    for (name, text) in [
        ("cs", "Zítra mám volno. Pojedeme do hor?"),
        ("ru", "Завтра я свободен. Поедем в горы?"),
        ("mixed", "ok, díky 👍 你好"),
    ] {
        save("guess", name, text.as_bytes());
    }
}
