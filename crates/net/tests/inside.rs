//! Disguises inside the program, in a process of their own: once they are there, they are there for all of it.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use msgr_net::net::Net;
use msgr_net::tor::{Entries, Inside, Rules, Tor, disguise_inside, missing, no_way, state_dir};
use zeroize::Zeroizing;

static DOOR: Mutex<Option<TcpListener>> = Mutex::new(None);
static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn open(names: &str) -> (i64, String) {
    SAID.lock().unwrap().push(format!("open {names}"));
    let at = DOOR.lock().unwrap().as_ref().unwrap().local_addr().unwrap();
    (7, format!("obfs4 {at}\nnonsense\nobfs4 nowhere"))
}

fn close(number: i64) {
    SAID.lock().unwrap().push(format!("close {number}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_is_reached_through_a_door_inside_the_program() {
    let bridge = include_str!("../bridges.txt").lines().find(|l| l.starts_with("obfs4")).unwrap();
    let rules = Rules { bridges: vec![bridge.to_owned()], only_bridges: true, ..Rules::default() };
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let (say, heard): (_, Receiver<[u8; 2]>) = channel();
    let ours = door.try_clone().unwrap();
    std::thread::spawn(move || {
        for stream in ours.incoming() {
            let mut first = [0; 2];
            if std::io::Read::read_exact(&mut stream.unwrap(), &mut first).is_ok() {
                _ = say.send(first);
            }
        }
    });
    *DOOR.lock().unwrap() = Some(door);
    disguise_inside(Inside { open, close });
    assert_eq!(missing(&["obfs4 1.2.3.4:5".into(), "новое 1.2.3.4:5".into()]), ["новое"]);
    assert!(!no_way(&Rules { only_bridges: true, ..Rules::default() }), "the built-in ones work");

    let key = Zeroizing::new([7; 32]);
    let net = Net::Tor(Tor::new(state_dir(), key, rules, Entries::default()));
    let run = tokio::spawn(async move { net.run().await });
    // SOCKS of version 5: `arti` has come to the door with its bridge.
    let first = tokio::task::spawn_blocking(move || heard.recv_timeout(Duration::from_secs(30)));
    assert_eq!(first.await.unwrap().unwrap()[0], 5);
    run.abort();
    assert!(run.await.is_err());
    let said = || SAID.lock().unwrap().clone();
    for _ in 0..200 {
        if said().len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(said(), ["open obfs4", "close 7"]);
}
