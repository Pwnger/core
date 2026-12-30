#![allow(dead_code)] // each test file takes what it needs

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use msgr_core::client::{Client, Options};
use msgr_core::identity::Seed;
use msgr_core::model::{Body, Message, MessageStatus};
use msgr_net::local::Local;
use msgr_net::net::Net;
use tokio::task::JoinHandle;

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("msgr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A network for tests: the addresses are files in `dir/net`.
pub fn local(dir: &Path) -> Arc<Local> {
    std::fs::create_dir_all(dir.join("net")).unwrap();
    Local::new(dir.join("net"))
}

pub fn fast(net: &Arc<Local>) -> Options {
    let pause = Duration::from_millis(100);
    Options { net: Some(Net::Local(net.clone())), pause, lan_port: 0, ..Options::default() }
}

/// A client and the switch of its internet.
pub fn person(dir: &Path, name: &str) -> (Arc<Client>, Arc<Local>) {
    let (net, path) = (local(dir), dir.join(format!("{name}.db")));
    let client = Client::create(&path, "pw", &Seed::generate().unwrap(), fast(&net)).unwrap();
    (Arc::new(client), net)
}

pub fn create(dir: &Path, name: &str) -> Arc<Client> {
    person(dir, name).0
}

pub fn start(client: &Arc<Client>) -> JoinHandle<()> {
    let client = client.clone();
    tokio::spawn(async move { client.run().await })
}

/// `MSGR_PATIENCE=5` makes all deadlines five times longer: for a run on a slow network with losses.
pub async fn until(what: &str, seconds: u64, mut ok: impl FnMut() -> bool) {
    let patience = std::env::var("MSGR_PATIENCE").ok().and_then(|p| p.parse().ok()).unwrap_or(1);
    let (start, seconds) = (Instant::now(), seconds * patience);
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(seconds), "waited in vain: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub fn texts(c: &Client, contact: u32) -> Vec<String> {
    let text = |m: Message| match m.body {
        Body::Text(t) if !m.outgoing => Some(t.plain()),
        _ => None,
    };
    c.messages(contact, 1000).unwrap().into_iter().filter_map(text).collect()
}

pub fn delivered(c: &Client, contact: u32) -> bool {
    let all = c.messages(contact, 1000).unwrap();
    all.iter().filter(|m| m.outgoing).all(|m| m.status == MessageStatus::Delivered)
}

pub fn confirmed(c: &Client, contact: u32) -> bool {
    c.contacts().unwrap().iter().any(|v| v.id == contact && v.confirmed)
}

/// Acquaints two clients over the network and returns their contact numbers for each other.
pub async fn befriend(a: &Arc<Client>, b: &Arc<Client>) -> (u32, u32) {
    let (at_a, link) = a.invite("Борис").unwrap();
    let at_b = b.join(&link, "Анна").unwrap();
    until("handshake", 30, || confirmed(a, at_a) && confirmed(b, at_b)).await;
    (at_a, at_b)
}

/// The attachment received in the last incoming message.
pub fn file(c: &Client, contact: u32) -> Option<Vec<u8>> {
    match c.messages(contact, 10).unwrap().iter().rfind(|m| !m.outgoing)?.body {
        Body::Media { blob, ready: true, .. } => c.media(blob).unwrap(),
        _ => None,
    }
}

/// Acquaints two clients with files.
pub fn pair(a: &Client, b: &Client) -> (u32, u32) {
    let (at_a, link) = a.invite("Борис").unwrap();
    let at_b = b.join(&link, "Анна").unwrap();
    for _ in 0..4 {
        b.import_bundle(&a.export_bundle().unwrap()).unwrap();
        a.import_bundle(&b.export_bundle().unwrap()).unwrap();
    }
    assert!(confirmed(a, at_a) && confirmed(b, at_b));
    (at_a, at_b)
}
