//! What a dump of this process would hold: the main keys are looked for in all its memory.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::process::Command;
use std::sync::Arc;

use msgr_guard::Secret;
use msgr_net::crypto::{hkdf, random};

use crate::client::Client;
use crate::model::{Attached, Kind};
use crate::testkit::{carry, friends, options};

const ALONE: &str = "MSGR_MEMORY_TEST";
const KEY: usize = 32;
const OTHER: &str = "a key in ordinary memory";

/// The same bytes otherwise, or the search would find what it compares with.
fn mask(key: &[u8]) -> [u8; KEY] {
    std::array::from_fn(|i| key[i] ^ 0x5a)
}

fn keys(c: &Client) -> Vec<(&'static str, [u8; KEY])> {
    let half = |seed: &[u8; 32], name: &[u8]| {
        let key = hkdf::<48>(b"msgr/v1/seed", seed, &[b"msgr/v1/id", name, &[0]]).unwrap();
        mask(&key[..KEY])
    };
    vec![
        ("the seed", c.identity.root(|seed| mask(seed))),
        ("the P-384 key", c.identity.root(|seed| half(seed, b"/p384"))),
        ("the ML-DSA key", c.identity.root(|seed| half(seed, b"/ml-dsa-87"))),
        ("the key of the database", c.db.key().with(|key| mask(key))),
        ("the key of names", c.db.names().with(|key| mask(key))),
        ("the key from the password", c.db.password_key("x").with(|key| mask(key))),
    ]
}

/// Where in the memory that goes into a dump each key lies.
fn found(keys: &[(&str, [u8; KEY])]) -> Vec<String> {
    let (maps, memory) =
        (std::fs::read_to_string("/proc/self/smaps"), File::open("/proc/self/mem"));
    let (maps, memory, mut out) = (maps.unwrap(), memory.unwrap(), Vec::new());
    let (mut at, mut name, mut piece) = (0..0_u64, "", vec![0; 1 << 20]);
    for line in maps.lines() {
        let ends = line.split(' ').next().and_then(|range| range.split_once('-'));
        let ends = ends.map(|(a, b)| [a, b].map(|n| u64::from_str_radix(n, 16)));
        if let Some([Ok(from), Ok(to)]) = ends {
            (at, name) = (from..to, line);
        }
        let Some(flags) = line.strip_prefix("VmFlags:") else { continue };
        if flags.contains(" dd") || !name.contains(" rw") {
            continue;
        }
        let mut from = at.start;
        while from < at.end {
            let most = piece.len().min((at.end - from) as usize);
            let Ok(len) = memory.read_at(&mut piece[..most], from) else { break };
            for i in 0..len.saturating_sub(KEY - 1) {
                let first = piece[i] ^ 0x5a;
                for (key, masked) in keys.iter().filter(|(_, masked)| masked[0] == first) {
                    if piece[i..i + KEY].iter().zip(masked).all(|(a, b)| a ^ 0x5a == *b) {
                        out.push(format!("{key} at {:x} of {name}", from + i as u64));
                    }
                }
            }
            if len <= KEY {
                break;
            }
            from += (len - KEY + 1) as u64;
        }
    }
    out
}

/// Everything that takes the main keys out for a moment.
fn live() -> Vec<String> {
    let (dir, a, b) = friends("memory");
    let blob = a.new_file().unwrap();
    a.write_file(blob, 0, &[7; 100_000]).unwrap();
    let (kind, name) = (Kind::File, "план".into());
    a.send_file(1, None, Attached { kind, blob, name, once: false }).unwrap();
    for i in 0..20 {
        a.send_text(1, format!("письмо {i}")).unwrap();
        b.send_text(1, format!("ответ {i}")).unwrap();
        carry(&a, &b);
        carry(&b, &a);
    }
    a.create_channel("Новости").unwrap();
    a.export_backup(&dir.0.join("copy")).unwrap();
    a.hide(1, "тихий омут").unwrap();
    a.check_password("x").unwrap();
    a.change_password("x", "y").unwrap();
    a.change_password("y", "x").unwrap();
    let path = dir.0.join("0");
    drop(Arc::into_inner(a));
    let a = Client::open(&path, "x", options(&dir)).unwrap();
    a.words("x").unwrap();
    b.send_text(1, "ещё").unwrap();
    carry(&b, &a);
    // In ordinary memory: a search that does not find this one proves nothing.
    let other = Box::new(random::<KEY>().unwrap());
    let all = [keys(&a), vec![(OTHER, mask(&other[..]))]].concat();
    let found = found(&all);
    drop(other);
    found
}

#[test]
fn the_main_keys_lie_only_in_their_own_pages() {
    if std::env::var_os(ALONE).is_some() {
        let found = live();
        assert!(!found.is_empty(), "the search is blind");
        let bad: Vec<_> = found.into_iter().filter(|at| !at.starts_with(OTHER)).collect();
        assert!(bad.is_empty(), "{}", bad.join("\n"));
        return;
    }
    // In a process of its own: the other tests have keys too, and a lot of memory.
    let name = concat!(module_path!(), "::the_main_keys_lie_only_in_their_own_pages");
    let name = name.split_once("::").unwrap().1;
    let mut again = Command::new(std::env::current_exe().unwrap());
    let run = again.args([name, "--exact", "--nocapture"]).env(ALONE, "1").output().unwrap();
    let said = [run.stdout, run.stderr].map(|out| String::from_utf8_lossy(&out).into_owned());
    assert!(run.status.success() && said[0].contains("1 passed"), "{}", said.concat());
}
