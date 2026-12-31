//! Shared by the internal tests: two clients and the transfer of records between them.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use msgr_net::local::Local;
use msgr_net::net::Net;

use crate::client::{Client, Options};
use crate::db::{DbError, Tx};
use crate::identity::Seed;
use crate::model::{self as m, Body, Contact, Kind, Message, Outgoing};
use crate::offline::Record;

pub struct Dir(pub PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Two in a common network for tests. The network does not work until `run` starts it.
pub fn setup(name: &str) -> (Dir, Arc<Client>, Arc<Client>) {
    let (dir, mut all) = people(name, 2);
    let (b, a) = (all.pop().unwrap(), all.pop().unwrap());
    (dir, a, b)
}

pub fn options(dir: &Dir) -> Options {
    let net = Some(Net::Local(Local::new(dir.0.join("net"))));
    Options { net, pause: Duration::from_millis(50), lan_port: 0, ..Options::default() }
}

/// This many people who do not know each other yet.
pub fn people(name: &str, count: usize) -> (Dir, Vec<Arc<Client>>) {
    // Tests run at the same time, and their names may be the same.
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("msgr-unit-{name}-{}-{number}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("net")).unwrap();
    let dir = Dir(dir);
    let make = |n: usize| {
        let (path, seed) = (dir.0.join(format!("{n}")), Seed::generate().unwrap());
        Arc::new(Client::create(&path, "x", &seed, options(&dir)).unwrap())
    };
    let all = (0..count).map(make).collect();
    (dir, all)
}

pub fn contact(c: &Client) -> Contact {
    c.db.get(&m::contact(1)).unwrap().unwrap()
}

pub fn change(c: &Client, f: impl FnOnce(&mut Contact)) {
    let write = |t: &mut Tx<'_>| {
        let mut contact = Contact::load(t, 1)?.unwrap();
        f(&mut contact);
        contact.save(t)
    };
    c.db.write::<_, DbError>(write).unwrap();
}

/// Reads the chat up to letter `seen`, with all its letters on the screen.
pub fn read(c: &Client, chat: u32, seen: u64) {
    let all: HashSet<u64> = c.messages(chat, 1000).unwrap().iter().map(|m| m.seq).collect();
    c.mark_read(chat, seen, all.iter().max().copied().unwrap_or(0), &all).unwrap();
}

pub fn texts(c: &Client) -> Vec<String> {
    let text = |m: Message| match m.body {
        Body::Text(t) if !m.outgoing => Some(t.plain()),
        _ => None,
    };
    c.messages(1, 100).unwrap().into_iter().filter_map(text).collect()
}

pub fn carry(from: &Client, to: &Client) {
    to.import_bundle(&from.export_bundle().unwrap()).unwrap();
}

pub fn outbox(c: &Client) -> Vec<(Vec<u8>, Outgoing)> {
    c.db.scan(&m::outbox()).unwrap()
}

/// Two who already know each other without any network. They have told each other everything.
pub fn friends(name: &str) -> (Dir, Arc<Client>, Arc<Client>) {
    let (dir, a, b) = setup(name);
    let (_, link) = a.invite("Борис").unwrap();
    b.join(&link, "Анна").unwrap();
    for _ in 0..4 {
        carry(&a, &b);
        carry(&b, &a);
    }
    for c in [&a, &b] {
        // The confirmations are there for neighbors: nobody waits for them here any more.
        for (key, _) in outbox(c) {
            c.db.write::<_, DbError>(|t| t.del(&key)).unwrap();
        }
        c.live().outbox.clear();
    }
    (dir, a, b)
}

pub fn bundle(records: &[Record]) -> Vec<u8> {
    let mut out = [&b"MSGRB1"[..], &(records.len() as u32).to_be_bytes()].concat();
    for r in records {
        out.push(r.kind);
        out.extend_from_slice(&r.data);
    }
    out
}

/// Sends a file as somebody would whose program has been changed: nothing about it is checked here.
pub fn force(a: &Client, file: &[u8], kind: Kind, name: &str) {
    let blob = a.new_file().unwrap();
    a.write_file(blob, 0, file).unwrap();
    let whole = a.hashed(blob, kind).unwrap();
    a.post(1, None, |t, _| {
        let key = Some(crate::files::key(t, blob)?);
        t.put(&m::blob(blob), &crate::files::Blob { loose: false, key, ..whole })?;
        t.gone.push(blob);
        let (size, name) = (file.len() as u32, name.to_owned());
        Ok(Body::Media { kind, blob, size, name, ready: true, once: false })
    })
    .unwrap();
}
