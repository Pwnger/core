//! Things done many times over must not leave more and more behind: memory, open files, space on disk.
//! The only test here: others in the same process would spoil the numbers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
#![cfg(target_os = "linux")]

mod common;

use std::sync::Arc;

use common::*;
use msgr_core::client::Client;
use msgr_core::model::{Attached, Body, Kind, Message};

/// Open files and private memory of this process in kilobytes.
fn held() -> (usize, usize) {
    let files = std::fs::read_dir("/proc/self/fd").unwrap().count();
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("RssAnon")).unwrap();
    (files, line.split_whitespace().nth(1).unwrap().parse().unwrap())
}

fn clear(c: &Client, chat: u32) {
    for m in c.messages(chat, 1000).unwrap() {
        c.remove_message(chat, m.seq).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_grows() {
    let dir = TempDir::new("leaks");
    let (a, b) = (create(&dir.0, "a"), create(&dir.0, "b"));
    let running = [start(&a), start(&b)];
    let (at_a, at_b) = befriend(&a, &b).await;
    let size = || std::fs::metadata(dir.0.join("a.db")).unwrap().len();
    let photo = Kind::Photo { width: 9, height: 9 };

    let mut talks = Vec::new();
    for round in 0..40 {
        for i in 0..5 {
            a.send_text(at_a, format!("a{i}")).unwrap();
            b.send_text(at_b, format!("b{i}")).unwrap();
        }
        a.send_media(at_a, vec![round; 300_000], photo).unwrap();
        // A big file is begun and given up.
        let blob = a.new_file().unwrap();
        for at in 0..8 {
            a.write_file(blob, at << 18, &vec![round; 1 << 18]).unwrap();
        }
        if round % 2 == 0 {
            a.drop_file(blob).unwrap();
        } else {
            let file = Attached { blob, kind: Kind::File, name: "f".into(), once: false };
            a.send_file(at_a, None, file).unwrap();
            // Not simply the last one: a letter may have come at this very moment.
            let file = |m: &Message| matches!(m.body, Body::Media { kind: Kind::File, .. });
            let sent = a.messages(at_a, 100).unwrap().into_iter().find(file).unwrap();
            a.remove_message(at_a, sent.seq).unwrap();
        }
        let photos = |c: &Client, chat| {
            let ready =
                |b: &Body| matches!(b, Body::Media { ready: true, kind: Kind::Photo { .. }, .. });
            c.messages(chat, 100).unwrap().iter().filter(|m| ready(&m.body)).count()
        };
        until("all has come", 30, || {
            texts(&a, at_a).len() == 5 && texts(&b, at_b).len() == 5 && photos(&b, at_b) == 1
        })
        .await;
        until("confirmed", 30, || delivered(&a, at_a) && delivered(&b, at_b)).await;
        clear(&a, at_a);
        clear(&b, at_b);
        talks.push((held().0, held().1, size()));
    }

    // Somebody opens and closes the app all day long.
    let mut opens = Vec::new();
    for _ in 0..40 {
        let c = person(&dir.0, "c").0;
        let task = start(&c);
        c.invite("Борис").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        task.abort();
        let _ = task.await;
        until("nobody holds a closed client", 5, || Arc::strong_count(&c) == 1).await;
        drop(c);
        std::fs::remove_file(dir.0.join("c.db")).unwrap();
        opens.push(held());
    }
    for task in running {
        task.abort();
    }

    println!("talks {talks:?}\nopens {opens:?}");
    // One moment may catch work half done; what leaks lifts even the least of the last rounds.
    let usual = |all: &[usize]| {
        let mut all = all[..20].to_vec();
        all.sort_unstable();
        all[10]
    };
    let least = |all: &[usize]| *all[30..].iter().min().unwrap();
    for (what, files, memory) in [
        (
            "talks",
            talks.iter().map(|t| t.0).collect::<Vec<_>>(),
            talks.iter().map(|t| t.1).collect::<Vec<_>>(),
        ),
        ("opens", opens.iter().map(|o| o.0).collect(), opens.iter().map(|o| o.1).collect()),
    ] {
        assert!(least(&files) <= usual(&files) + 2, "{what}: open files {files:?}");
        assert!(least(&memory) < usual(&memory) + 3_000, "{what}: memory {memory:?}");
    }
    // It stays between 3 and 6.5 MB, whenever the compaction gets its turn; the photos alone would be 9 MB by round 30.
    let disk = talks[30..].iter().map(|t| t.2).min().unwrap();
    assert!(disk < 7_500_000, "disk {talks:?}");
}
