//! A group on the network: everyone writes to everyone directly, the admin acquaints them all.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use msgr_core::client::Client;
use msgr_core::model::{Body, Kind, Message, MessageStatus, Standing};
use msgr_net::net::State;

fn messages(c: &Client) -> Vec<Message> {
    let id = c.groups().unwrap()[0].id;
    c.messages(id, 1000).unwrap()
}

/// How many messages from others contain this text.
fn heard(c: &Client, text: &str) -> usize {
    let has =
        |m: &Message| matches!(&m.body, Body::Text(t) if !m.outgoing && t.plain().contains(text));
    messages(c).iter().filter(|m| has(m)).count()
}

fn confirmed(c: &Client) -> bool {
    messages(c).iter().all(|m| !m.outgoing || m.status == MessageStatus::Delivered)
}

#[tokio::test(flavor = "multi_thread")]
async fn five_people_talk_and_one_comes_back() {
    let dir = TempDir::new("group");
    let all: Vec<_> = (0..5).map(|n| person(&dir.0, &n.to_string())).collect();
    let tasks: Vec<_> = all.iter().map(|(c, _)| start(c)).collect();
    let (a, _) = &all[0];
    let mut known = Vec::new();
    for (c, _) in &all[1..] {
        known.push(befriend(a, c).await.0);
    }
    let id = a.create_group("Поход", "Аня").unwrap();
    known.iter().for_each(|c| a.invite_to_group(id, *c).unwrap());
    for (n, (c, _)) in all.iter().enumerate().skip(1) {
        until("invitation", 30, || !c.groups().unwrap().is_empty()).await;
        c.join_group(c.groups().unwrap()[0].id, &format!("Имя {n}")).unwrap();
    }
    let ready = |c: &Client| {
        let g = &c.groups().unwrap()[0];
        g.standing == Standing::Member
            && g.members.len() == 5
            && g.members.iter().all(|m| m.me || m.contact.is_some())
    };
    until("everyone knows each other", 60, || all.iter().all(|(c, _)| ready(c))).await;

    let say = |c: &Arc<Client>, text: &str| {
        c.send_text(c.groups().unwrap()[0].id, text).unwrap();
    };
    for (n, (c, _)) in all.iter().enumerate() {
        say(c, &format!("все {n}"));
        say(c, &format!("длинное {}", "слово ".repeat(400)));
    }
    until("everyone heard everyone", 60, || {
        all.iter().all(|(c, _)| heard(c, "все ") == 4 && heard(c, "длинное") == 4 && confirmed(c))
    })
    .await;
    let photo: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let (b, _) = &all[1];
    let chat = b.groups().unwrap()[0].id;
    b.send_media(chat, photo.clone(), Kind::Photo { width: 640, height: 480 }).unwrap();
    let got = |c: &Client| {
        let blob = messages(c).into_iter().find_map(|m| match m.body {
            Body::Media { blob, ready: true, .. } => Some(blob),
            _ => None,
        });
        blob.is_some_and(|blob| c.media(blob).unwrap().as_ref() == Some(&photo))
    };
    until("everyone has the photo", 60, || all.iter().all(|(c, _)| got(c)) && confirmed(b)).await;

    // One disappeared. Those who know them only through the group keep no constant connection with them, but as soon as they
    // return, their letters come at once, not by the resend schedule.
    let (lost, net) = &all[4];
    net.cut(true);
    until("no connection", 10, || lost.status().net == State::Offline).await;
    for (c, _) in &all[..4] {
        say(c, "пока тебя не было");
    }
    say(lost, "я без связи");
    until("the others", 60, || all[..4].iter().all(|(c, _)| heard(c, "пока") == 3)).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!((heard(lost, "пока"), heard(a, "без связи")), (0, 0));
    net.cut(false);
    let back = Instant::now();
    until("came back", 30, || {
        heard(lost, "пока") == 4 && all[..4].iter().all(|(c, _)| heard(c, "без связи") == 1)
    })
    .await;
    println!("after the return: {:.1} s", back.elapsed().as_secs_f32());

    // The removed one hears nothing any more, the rest go on talking.
    a.remove_member(id, &lost.fingerprint()).unwrap();
    until("everyone has the list", 30, || {
        all[..4].iter().all(|(c, _)| c.groups().unwrap()[0].members.len() == 4)
            && lost.groups().unwrap()[0].standing == Standing::Out
    })
    .await;
    for (c, _) in &all[..4] {
        say(c, "без него");
    }
    until("without them", 30, || all[..4].iter().all(|(c, _)| heard(c, "без него") == 3)).await;
    assert_eq!(heard(lost, "без него"), 0);
    tasks.iter().for_each(|t| t.abort());
}
