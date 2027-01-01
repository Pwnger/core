//! The real Tor network. Run: `cargo test -p msgr-net --test tor -- --ignored --nocapture`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::time::{Duration, Instant};

use msgr_net::link::{REPLY_SMALL, answer, ask, forward, now, read, seal_request};
use msgr_net::net::{Net, State, Step, onion};
use msgr_net::store::{ENVELOPE, Request, Response};
use msgr_net::tor::{Entries, Rules, Tor, missing, state_dir};
use zeroize::Zeroizing;

async fn start(seed: u8, rules: Rules) -> (Net, tokio::task::JoinHandle<()>) {
    let net =
        Net::Tor(Tor::new(state_dir(), Zeroizing::new([seed; 32]), rules, Entries::default()));
    let runner = net.clone();
    let run = tokio::spawn(async move { runner.run().await });
    let at = Instant::now();
    net.state().wait_for(|s| *s == State::Ready).await.unwrap();
    println!("the network is ready in {:.1} s", at.elapsed().as_secs_f32());
    (net, run)
}

#[ignore = "needs the Tor network"]
#[tokio::test(flavor = "multi_thread")]
async fn a_request_crosses_the_real_tor_network() {
    // `RUST_LOG=tor_hsservice=debug,tor_hsclient=debug` shows where the time goes.
    let filter = tracing_subscriber::EnvFilter::from_default_env();
    tracing_subscriber::fmt().with_ansi(false).with_env_filter(filter).init();
    let avoid = Rules { avoid_entry: vec![*b"DE"], ..Rules::default() };
    let ((host, host_run), (guest, guest_run)) =
        tokio::join!(start(1, Rules::default()), start(2, avoid));
    let secret = Zeroizing::new(msgr_net::crypto::random().unwrap());
    let to = onion(&secret);
    let serve = || {
        let mut incoming = host.listen(&secret);
        tokio::spawn(async move {
            while let Some(mut stream) = incoming.recv().await {
                tokio::spawn(async move {
                    let request = read(&mut stream).await.unwrap();
                    let same = match &request {
                        Request::Put { envelope, .. } => {
                            Response::Record(envelope.clone()).encode(request.reply_size()).unwrap()
                        }
                        _ => vec![5; REPLY_SMALL],
                    };
                    answer(&mut stream, &same).await.unwrap();
                });
            }
        })
    };
    let first = serve();
    let request =
        |n: u8| Request::Put { ticket: [0; 48], tok: [0; 32], envelope: vec![n; ENVELOPE] };
    let at = Instant::now();
    while ask(&guest, &to, &request(0)).await.is_err() {
        println!("no answer yet: {:.1} s", at.elapsed().as_secs_f32());
        assert!(at.elapsed() < Duration::from_secs(300));
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    println!("the first answer {:.1} s after the start of the service", at.elapsed().as_secs_f32());
    for n in 1..=5 {
        let at = Instant::now();
        // A stream through six nodes breaks now and then: the client retries in the same way.
        let got = loop {
            match ask(&guest, &to, &request(n)).await {
                Ok(got) => break got,
                Err(e) => println!("request {n}: {e:?} in {:.1} s", at.elapsed().as_secs_f32()),
            }
            assert!(at.elapsed() < Duration::from_secs(180));
        };
        println!("request {n}: {:.2} s", at.elapsed().as_secs_f32());
        assert_eq!(got, Response::Record(vec![n; ENVELOPE]));
    }
    // The carrier of someone else's request does not know the reply size and waits for the end of the stream,
    // and in Tor that is always an error.
    let (sealed, _) = seal_request(&Zeroizing::new([3; 32]), [4; 48], &request(6), now()).unwrap();
    let frame = sealed.encode().unwrap();
    let at = Instant::now();
    let carried = loop {
        if let Ok(reply) = forward(&guest, &to, &frame).await {
            break reply;
        }
        assert!(
            at.elapsed() < Duration::from_secs(180),
            "the answer to another request did not arrive"
        );
    };
    assert_eq!(carried, [5; REPLY_SMALL]);
    let at = Instant::now();
    assert!(ask(&guest, &onion(&Zeroizing::new([7; 32])), &request(9)).await.is_err());
    println!("no such service: known in {:.1} s", at.elapsed().as_secs_f32());
    // The service was closed and at once opened again, and then the rules changed: the address is the same, and it answers.
    first.abort();
    let _ = first.await;
    let _again = serve();
    for step in ["the service is open again", "the rules changed"] {
        let at = Instant::now();
        while ask(&guest, &to, &request(7)).await.is_err() {
            assert!(at.elapsed() < Duration::from_secs(300), "{step}, but no answer");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        println!("{step}: an answer in {:.1} s", at.elapsed().as_secs_f32());
        host.set_rules(Rules { avoid_entry: vec![*b"FR"], ..Rules::default() });
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    // There are no bridges, and we are told to go through them only: we do not go directly.
    // Where their program is installed, the built-in ones are the way.
    guest.set_rules(Rules { only_bridges: true, ..Rules::default() });
    let settled = async {
        if missing(&["obfs4".to_owned()]).is_empty() {
            let mut journal = guest.journal();
            let built_in = |(_, step): &(_, Step)| *step == Step::BuiltIn;
            journal.wait_for(|all| all.iter().any(built_in)).await.unwrap();
        } else {
            guest.state().wait_for(|s| *s == State::Blocked).await.unwrap();
            assert!(ask(&guest, &to, &request(8)).await.is_err());
        }
    };
    tokio::time::timeout(Duration::from_secs(150), settled).await.expect("only bridges");
    host_run.abort();
    guest_run.abort();
    let _ = tokio::join!(host_run, guest_run);
    assert_eq!(*host.state().borrow(), State::Off);
}

/// Every kind of built-in bridges leads into Tor by itself: a list out of date is noticed here.
async fn bridges_lead_into_tor(kind: &str) {
    let lines = include_str!("../bridges.txt").lines().filter(|l| l.starts_with(kind));
    let bridges = lines.map(str::to_owned).collect();
    let rules = Rules { bridges, only_bridges: true, ..Rules::default() };
    assert_eq!(missing(&rules.bridges), [""; 0], "no bridge program");
    let started = tokio::time::timeout(Duration::from_secs(300), start(7, rules)).await;
    let (net, run) = started.expect(kind);
    // The other kinds are the next ways: they must not have been needed.
    let helped = net.journal().borrow().iter().any(|(_, step)| *step == Step::BuiltIn);
    assert!(!helped, "{kind}");
    run.abort();
}

#[ignore = "needs the Tor network and lyrebird"]
#[tokio::test(flavor = "multi_thread")]
async fn built_in_obfs4_leads_into_tor() {
    bridges_lead_into_tor("obfs4").await;
}

#[ignore = "needs the Tor network and lyrebird"]
#[tokio::test(flavor = "multi_thread")]
async fn built_in_snowflake_leads_into_tor() {
    bridges_lead_into_tor("snowflake").await;
}

/// A file that everybody takes: the way out of Tor works, and the one past it, and the site talks to us.
#[ignore = "needs the Tor network"]
#[tokio::test(flavor = "multi_thread")]
async fn a_site_is_reached_through_an_exit() {
    let (net, run) = start(7, Rules::default()).await;
    let list = include_str!("../../translate/languages.txt");
    let line = list.lines().find(|line| line.starts_with("cs en lex ")).unwrap();
    let [_, _, _, size, hash, path] = line.split(' ').collect::<Vec<_>>()[..] else { panic!() };
    let path = &format!("/pwn-all/pwnger-translator/resolve/main{path}");
    let size: u32 = size.parse().unwrap();
    for (from, direct) in [(0, false), (size - 100_000, false), (0, true), (size - 100_000, true)] {
        let at = Instant::now();
        let got = loop {
            let host = "huggingface.co";
            match msgr_net::web::rest(&net, (host, direct), path, from, size).await {
                Ok(mut rest) => {
                    let mut got = Vec::new();
                    tokio::io::AsyncReadExt::read_to_end(&mut rest, &mut got).await.unwrap();
                    break got;
                }
                Err(e) => println!("{e:?} in {:.1} s", at.elapsed().as_secs_f32()),
            }
            assert!(at.elapsed() < Duration::from_secs(300));
        };
        println!("{} bytes in {:.1} s", got.len(), at.elapsed().as_secs_f32());
        assert_eq!(got.len() as u32, size - from);
        if from == 0 {
            let found = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &got);
            assert_eq!(hex::encode(found), hash);
        }
    }
    run.abort();
}
