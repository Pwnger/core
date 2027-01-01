//! The real program on the test network: a link from `link` fits the mailbox from `run`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use msgr_net::link::ask;
use msgr_net::local::Local;
use msgr_net::net::{Net, State};
use msgr_net::pass::{terms, ticket};
use msgr_net::store::{ENVELOPE, Request, Response, record_id};
use msgr_net::text::decode_link;

fn start(dir: &Path, args: &[&str], secret: &str, language: &str) -> Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pwnger-mailbox"))
        .args(args)
        .env("MSGR_LAB", dir)
        .env("LC_ALL", language)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The program may refuse before it reads the secret.
    let _ = writeln!(child.stdin.take().unwrap(), "{secret}");
    child
}

fn say(dir: &Path, args: &[&str], secret: &str, language: &str) -> (bool, String) {
    let Output { status, stdout, stderr } =
        start(dir, args, secret, language).wait_with_output().unwrap();
    (status.success(), String::from_utf8([stdout, stderr].concat()).unwrap().trim().to_owned())
}

#[tokio::test]
async fn a_link_opens_the_mailbox_of_the_same_secret() {
    let dir = std::env::temp_dir().join(format!("msgr-mailbox-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (_, secret) = say(&dir, &["new"], "", "C");
    let (_, other) = say(&dir, &["new"], "", "C");
    assert_ne!(secret, other);
    let open = |link: &str| {
        let raw = decode_link("msgrbox:1:", link).unwrap();
        let (at, pass) = raw.split_first_chunk::<32>().unwrap();
        (*at, <[u8; 48]>::try_from(pass).unwrap())
    };
    let (at, pass) = open(&say(&dir, &["link", "--megabytes", "17"], &secret, "C").1);
    let (same, second) = open(&say(&dir, &["link"], &secret, "C").1);
    assert!(at == same && pass != second, "every owner has their own link");
    assert_eq!((terms(&pass).unwrap().megabytes, terms(&second).unwrap().megabytes), (17, 50));
    let foreign = open(&say(&dir, &["link"], &other, "C").1);
    assert_ne!(foreign.0, at);

    // There is no internet at first: the `cut` file of the test network says so.
    std::fs::write(dir.join("cut"), "").unwrap();
    let mut service = start(&dir, &["run", "--megabytes", "16"], &secret, "ru_RU.UTF-8");
    let mut said = BufReader::new(service.stdout.take().unwrap()).lines();
    assert_eq!(said.next().unwrap().unwrap(), "интернета нет, ждём");
    std::fs::remove_file(dir.join("cut")).unwrap();
    assert_eq!(said.next().unwrap().unwrap(), "на связи через Tor");
    let net = Net::Local(Local::new(dir.clone()));
    let runner = net.clone();
    let run = tokio::spawn(async move { runner.run().await });
    net.state().wait_for(|s| *s == State::Ready).await.unwrap();
    let envelope = vec![3; ENVELOPE];
    let put = Request::Put {
        ticket: ticket(&pass, 5).unwrap(),
        tok: [4; 32],
        envelope: envelope.clone(),
    };
    while ask(&net, &at, &put).await.is_err() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let fetch = |pass, ack| Request::Fetch { pass, ack, wait: 0, blocked: vec![], born: [0; 8] };
    let got = ask(&net, &at, &fetch(pass, [0; 8])).await.unwrap();
    assert_eq!(got, Response::Record(envelope.clone()));
    assert_eq!(ask(&net, &at, &fetch(second, [0; 8])).await.unwrap(), Response::Empty);
    assert_eq!(ask(&net, &at, &fetch(foreign.1, [0; 8])).await.unwrap(), Response::Refused);
    let ack = record_id(&envelope);
    assert_eq!(ask(&net, &at, &fetch(pass, ack)).await.unwrap(), Response::Empty);
    run.abort();

    // An ordinary stop of the service is not an error.
    let pid = service.id().to_string();
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    assert!(service.wait().unwrap().success());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mistakes_are_explained() {
    let dir = Path::new("/nonexistent");
    let (good, text) = say(dir, &[], "", "en_US.UTF-8");
    assert!(good && text.contains("a new mailbox secret"));
    let (_, secret) = say(dir, &["new"], "", "C");
    for (args, secret, language, answer) in [
        (&["run"][..], "msgrkey:1:oops", "C", "! This is not a mailbox secret"),
        (&["link"], "", "ru_RU.UTF-8", "! Это не секрет ящика"),
        (&["link", "--days", "0"], &secret, "C", "a link for one owner"),
        (&["link", "--day", "3"], &secret, "C", "a link for one owner"),
        (&["link", "365"], &secret, "C", "a link for one owner"),
        (&["new", "more"], &secret, "C", "a new mailbox secret"),
        (&["rnu"], &secret, "C", "a new mailbox secret"),
        (&["run", "--megabytes"], &secret, "C", "all mail stays in memory"),
        (&["run", "--megabytes", "15"], &secret, "C", "at least 16"),
        // Without a secret too: a link that the service could not serve is never made.
        (&["link", "--megabytes", "15"], "", "C", "at least 16"),
    ] {
        let (good, text) = say(dir, args, secret, language);
        assert!(!good && text.contains(answer), "{args:?}: {text}");
    }
}
