//! Load on a mailbox over the real Tor:
//! `load <owners> <messages per second> <seconds>`, owner links go to standard input, one per line.
//! Every owner keeps polling over its own circuits, messages come from a separate writer on a Poisson
//! schedule and do not wait for the previous ones. Prints a JSON line.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use msgr_net::crypto::random;
use msgr_net::link::{Failure, dial, talk};
use msgr_net::net::{Net, State};
use msgr_net::pass::ticket;
use msgr_net::store::{ENVELOPE, Pass, RecordId, Request, Response, record_id};
use msgr_net::text::decode_link;
use msgr_net::tor::{Entries, Rules, Tor, state_dir};
use tokio::task::JoinSet;
use zeroize::Zeroizing;

/// A message that was due to be sent: when it was accepted and when it was received.
#[derive(Clone, Copy)]
struct Letter {
    due: Instant,
    put: Option<f64>,
    arrived: Option<f64>,
}

#[derive(Default)]
struct Seen {
    letters: Mutex<HashMap<RecordId, Letter>>,
    ready: AtomicU64,
    refused: AtomicU64,
    unreachable: AtomicU64,
    broken: AtomicU64,
}

/// The share is counted from all messages: one that never arrived is infinitely long. JSON has no infinity.
fn quantile(all: &[Letter], of: impl Fn(&Letter) -> Option<f64>, q: f64) -> String {
    let mut all: Vec<f64> = all.iter().map(|l| of(l).unwrap_or(f64::INFINITY)).collect();
    all.sort_by(f64::total_cmp);
    let at = ((all.len() as f64 * q).ceil() as usize).saturating_sub(1);
    all.get(at).filter(|v| v.is_finite()).map_or("null".into(), |v| format!("{v:.2}"))
}

async fn owner(net: Net, at: [u8; 32], pass: Pass, whose: u32, seen: Arc<Seen>) {
    let (mut ack, mut met) = ([0; 8], false);
    loop {
        let request = Request::Fetch { pass, ack, wait: 300, blocked: Vec::new(), born: [0; 8] };
        let got = match dial(&net, &at, Some(whose)).await {
            Ok(stream) => {
                if !std::mem::replace(&mut met, true) {
                    seen.ready.fetch_add(1, Relaxed);
                }
                talk(stream, &request).await
            }
            Err(e) => Err(e),
        };
        ack = [0; 8];
        match got {
            Ok(Response::Record(letter)) => {
                ack = record_id(&letter);
                if let Some(l) = seen.letters.lock().unwrap().get_mut(&ack) {
                    l.arrived.get_or_insert(l.due.elapsed().as_secs_f64());
                }
            }
            Ok(Response::Empty) => {}
            _ => tokio::time::sleep(Duration::from_secs(2)).await,
        }
    }
}

async fn write(net: Net, at: [u8; 32], pass: Pass, whose: u32, envelope: Vec<u8>, seen: Arc<Seen>) {
    let id = record_id(&envelope);
    let request = Request::Put { ticket: ticket(&pass, 7).unwrap(), tok: [0; 32], envelope };
    let got = match dial(&net, &at, Some(whose)).await {
        Ok(stream) => talk(stream, &request).await,
        Err(e) => Err(e),
    };
    match got {
        Ok(Response::Empty) => {
            let mut all = seen.letters.lock().unwrap();
            let l = all.get_mut(&id).unwrap();
            l.put = Some(l.due.elapsed().as_secs_f64());
        }
        Ok(_) => drop(seen.refused.fetch_add(1, Relaxed)),
        Err(Failure::Unreachable) => drop(seen.unreachable.fetch_add(1, Relaxed)),
        Err(Failure::Broken) => drop(seen.broken.fetch_add(1, Relaxed)),
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<f64> = std::env::args().skip(1).map(|a| a.parse().unwrap()).collect();
    let (count, rate, seconds) = (args[0] as usize, args[1], args[2]);
    let links: Vec<([u8; 32], Pass)> = std::io::stdin()
        .lines()
        .take(count)
        .map(|line| {
            let raw = decode_link("msgrbox:1:", &line.unwrap()).unwrap();
            (raw[..32].try_into().unwrap(), raw[32..].try_into().unwrap())
        })
        .collect();
    assert_eq!(links.len(), count, "fewer links than owners");
    let seed = Zeroizing::new(random().unwrap());
    let tor = || Tor::new(state_dir(), seed, Rules::default(), Entries::default());
    let net = Net::lab().unwrap_or_else(|| Net::Tor(tor()));
    let (seen, running) = (Arc::new(Seen::default()), net.clone());
    tokio::spawn(async move { running.run().await });
    net.state().wait_for(|s| *s == State::Ready).await.unwrap();
    let began = Instant::now();
    for (i, (at, pass)) in links.iter().enumerate() {
        tokio::spawn(owner(net.clone(), *at, *pass, 2 * i as u32 + 1, seen.clone()));
        // All at once they would look like a spike to the Tor network.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    while (seen.ready.load(Relaxed) as usize) < count && began.elapsed().as_secs() < 180 {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (ready, met) = (seen.ready.load(Relaxed), began.elapsed().as_secs_f64());
    // Due times are set in advance and time is counted from them: lag of the load itself shows too.
    let (mut due, mut writers) = (Instant::now(), JoinSet::new());
    let end = due + Duration::from_secs_f64(seconds);
    loop {
        let [a, b, c, d] = random::<4>().unwrap();
        let part = f64::from(u16::from_be_bytes([a, b])) / 65_536.0;
        due += Duration::from_secs_f64(-(1.0 - part).ln() / rate);
        if due >= end {
            break;
        }
        tokio::time::sleep_until(due.into()).await;
        let i = usize::from(u16::from_be_bytes([c, d])) % count;
        let (at, pass) = links[i];
        let envelope = random::<32>().unwrap().repeat(ENVELOPE / 32 + 1)[..ENVELOPE].to_vec();
        let letter = Letter { due, put: None, arrived: None };
        seen.letters.lock().unwrap().insert(record_id(&envelope), letter);
        writers.spawn(write(net.clone(), at, pass, 2 * i as u32 + 2, envelope, seen.clone()));
    }
    // The last messages need time to arrive.
    let last = async {
        while writers.join_next().await.is_some() {}
        while seen.letters.lock().unwrap().values().any(|l| l.put.is_some() && l.arrived.is_none())
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(90), last).await;
    let all: Vec<Letter> = seen.letters.lock().unwrap().values().copied().collect();
    let put = |q| quantile(&all, |l| l.put, q);
    let arrived = |q| quantile(&all, |l| l.arrived, q);
    println!(
        "{{\"owners\": {count}, \"ready\": {ready}, \"ready_s\": {met:.1}, \"rate\": {rate}, \
         \"seconds\": {seconds}, \"sent\": {}, \"put\": {}, \"arrived\": {}, \"refused\": {}, \
         \"unreachable\": {}, \"broken\": {}, \"put_p50\": {}, \"put_p95\": {}, \"p50\": {}, \
         \"p95\": {}, \"p99\": {}}}",
        all.len(),
        all.iter().filter(|l| l.put.is_some()).count(),
        all.iter().filter(|l| l.arrived.is_some()).count(),
        seen.refused.load(Relaxed),
        seen.unreachable.load(Relaxed),
        seen.broken.load(Relaxed),
        put(0.5),
        put(0.95),
        arrived(0.5),
        arrived(0.95),
        arrived(0.99),
    );
}
