//! Exchange over Bluetooth LE between two virtual adapters of the kernel (needs root, btvirt and bluetoothd).
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bluer::gatt::WriteOp;
use bluer::gatt::remote::{Characteristic, CharacteristicWriteRequest};
use bluer::{Adapter, Device};
use msgr_bluetooth::serve;
use msgr_core::client::{Client, Options};
use msgr_core::identity::Seed;
use msgr_core::model::{Body, Kind, MessageStatus};
use msgr_core::nearby::Near;
use msgr_net::local::Local;
use msgr_net::net::{Net, State};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Radio(Child);

impl Drop for Radio {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(150), "waited in vain: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Not by the search: BlueZ may go on saying that it searches when the radio is silent already.
async fn silent(adapter: &Adapter) {
    let start = Instant::now();
    while adapter.active_advertising_instances().await.unwrap() > 0 {
        assert!(start.elapsed() < Duration::from_secs(20), "the advertisement is not removed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn characteristic(device: &Device) -> Characteristic {
    const SERVICE: u128 = 0x8d0c_41f7_53b2_4e6a_9b1e_f02c_77a6_d354;
    const PIPE: u128 = 0x8d0c_41f8_53b2_4e6a_9b1e_f02c_77a6_d354;
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(60), "the characteristic is not found");
        tokio::time::sleep(Duration::from_millis(500)).await;
        if !device.is_connected().await.unwrap_or(false) && device.connect().await.is_err() {
            continue;
        }
        for service in device.services().await.unwrap_or_default() {
            if service.uuid().await.is_ok_and(|id| id.as_u128() == SERVICE) {
                for one in service.characteristics().await.unwrap_or_default() {
                    if one.uuid().await.is_ok_and(|id| id.as_u128() == PIPE) {
                        return one;
                    }
                }
            }
        }
    }
}

/// The other side as Windows does it, written anew: `number[1] | bytes`, 255 is the end.
async fn by_pieces(client: &Client, from: &Adapter, to: &Adapter) {
    let device = from.device(to.address().await.unwrap()).unwrap();
    let pipe = characteristic(&device).await;
    // Whoever writes without asking to be told first gets nothing, and does not spoil it for the others.
    let early = pipe.write_io().await.unwrap();
    for _ in 0..5 {
        let _ = early.send(&[0, 1, 2]).await;
    }
    drop(early);
    tokio::time::sleep(Duration::from_secs(1)).await;
    // An empty piece looks like a neighbour who left at once. After such a one BlueZ may ask about nobody else, so the service
    // is offered anew, and the next neighbour is heard.
    let how = CharacteristicWriteRequest { op_type: WriteOp::Command, ..Default::default() };
    pipe.write_ext(&[], &how).await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    device.disconnect().await.unwrap();
    let pipe = characteristic(&device).await;
    let told = pipe.notify_io().await.unwrap();
    let write = pipe.write_io().await.unwrap();
    let (near, far) = tokio::io::duplex(8 * 1024);
    let (mut rest, mut into) = tokio::io::split(far);
    let inward = async {
        for number in (0..255_u8).cycle() {
            let piece = told.recv().await.unwrap();
            if piece == [255] {
                break;
            }
            assert_eq!(piece[0], number, "a piece is lost");
            into.write_all(&piece[1..]).await.unwrap();
        }
        into.shutdown().await.unwrap();
    };
    let outward = async {
        for number in (0..255_u8).cycle() {
            let mut piece = vec![number];
            piece.resize(write.mtu() - 3, 0);
            let n = rest.read(&mut piece[1..]).await.unwrap();
            if n == 0 {
                break;
            }
            write.send(&piece[..=n]).await.unwrap();
        }
        write.send(&[255]).await.unwrap();
    };
    let talk = async { client.sync(near, Near::Bluetooth, true).await.unwrap() };
    tokio::join!(inward, outward, talk);
    device.disconnect().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn neighbours_exchange_over_bluetooth() {
    if std::fs::OpenOptions::new().write(true).open("/dev/vhci").is_err() {
        eprintln!("SKIPPED: no access to /dev/vhci, Bluetooth is not checked");
        return;
    }
    let btvirt = Command::new("btvirt").args(["-L", "-l2"]).stdout(Stdio::null()).spawn();
    let _radio = Radio(btvirt.expect("btvirt from the bluez-test-tools package"));

    let session = bluer::Session::new().await.unwrap();
    let mut adapters = Vec::new();
    let start = Instant::now();
    while adapters.len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(20), "bluetoothd did not see the adapters");
        tokio::time::sleep(Duration::from_millis(200)).await;
        adapters.clear();
        for name in session.adapter_names().await.unwrap_or_default() {
            let Ok(adapter) = session.adapter(&name) else { continue };
            // The test does not touch the real adapters of the machine.
            if adapter.address().await.is_ok_and(|a| a.0.starts_with(&[0x00, 0xaa, 0x01])) {
                adapters.push(adapter);
            }
        }
    }

    let dir = std::env::temp_dir().join(format!("msgr-bt-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("net")).unwrap();
    let create = |name: &str| {
        let seed = Seed::generate().unwrap();
        let (net, pause) = (Local::new(dir.join("net")), Duration::from_millis(100));
        // Port 0 means no beacons of the local network: we check the radio.
        let options = Options {
            net: Some(Net::Local(net.clone())),
            pause,
            lan_port: 0,
            ..Options::default()
        };
        (Arc::new(Client::create(&dir.join(name), "x", &seed, options).unwrap()), net)
    };
    let run = |c: &Arc<Client>| {
        let c = c.clone();
        tokio::spawn(async move { c.run().await })
    };
    let ((a, internet), (b, _)) = (create("a"), create("b"));
    let (far, gate) = (create("far").0, create("gate").0);

    // Anna gets to know a far contact over the internet, and then her connection is gone.
    let (to_far, link) = a.invite("Далёкий").unwrap();
    let from_far = far.join(&link, "Анна").unwrap();
    let mut runs = vec![run(&a), run(&far)];
    until("meeting over the internet", || {
        a.contacts().unwrap()[0].confirmed && far.contacts().unwrap()[0].confirmed
    })
    .await;
    internet.cut(true);
    until("connection lost", || a.status().net == State::Offline).await;
    let (at_a, link) = a.invite("Борис").unwrap();
    let at_b = b.join(&link, "Анна").unwrap();
    a.send_text(at_a, "по радио").unwrap();
    a.send_media(at_a, vec![9; 60_000], Kind::Voice { ms: 1000 }).unwrap();
    for c in [&a, &b] {
        c.set_offline(true).unwrap();
    }
    let default = session.default_adapter().await.unwrap();
    let (mut tasks, mut whole, radios) = (Vec::new(), None, adapters.clone());
    for (c, adapter) in [&a, &b].into_iter().zip(adapters) {
        let c = c.clone();
        // One side works as in clients where the system picks the adapter. The real one is not touched.
        if adapter.name() == default.name() {
            whole = Some(c.clone());
            runs.push(tokio::spawn(msgr_bluetooth::run(c)));
        } else {
            let task = |c: Arc<Client>, on: bluer::Adapter| {
                tokio::spawn(async move { serve(&c, &on).await })
            };
            tasks
                .push((task(c.clone(), adapter.clone()), move || task(c.clone(), adapter.clone())));
        }
    }

    // The handshake, the text, the attachment and the acknowledgements all go over the radio.
    until("messages", || {
        let got = b.messages(at_b, 10).unwrap();
        let voice =
            |m: &msgr_core::model::Message| matches!(m.body, Body::Media { ready: true, .. });
        got.iter().any(|m| m.body == Body::Text("по радио".into())) && got.iter().any(voice)
    })
    .await;
    until("confirmations", || {
        a.messages(at_a, 10).unwrap().iter().all(|m| m.status == MessageStatus::Delivered)
    })
    .await;
    until("both see each other", || a.status().nearby == 1 && b.status().nearby == 1).await;

    // Anna, radio, Boris, his neighbour with internet. Boris does not go online himself.
    gate.set_offline(true).unwrap();
    gate.set_share(true).unwrap();
    runs.push(run(&gate));
    let (near, other) = (b.clone(), gate.clone());
    runs.push(tokio::spawn(async move {
        loop {
            let (x, y) = tokio::io::duplex(100_000);
            let _ = tokio::join!(near.sync(x, Near::Lan, true), other.sync(y, Near::Lan, false));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }));
    let has = |c: &Client, at, text: &str| {
        let text = Body::Text(text.into());
        c.messages(at, 10).unwrap().iter().any(|m| !m.outgoing && m.body == text)
    };
    a.send_text(to_far, "радио, люди, интернет").unwrap();
    far.send_text(from_far, "и обратно").unwrap();
    until("there", || has(&far, from_far, "радио, люди, интернет")).await;
    until("back", || has(&a, to_far, "и обратно")).await;
    assert!(a.status().carried && a.status().net == State::Offline);

    // Under a new name everything goes on the air anew, and the neighbours find each other again.
    a.move_on();
    b.move_on();
    let mut anew = Vec::new();
    for (task, again) in tasks {
        tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap().unwrap();
        anew.push(again());
    }
    a.send_text(at_a, "под новым именем").unwrap();
    until("under the new name", || has(&b, at_b, "под новым именем")).await;

    // Windows cannot open a channel: it writes into a characteristic, and notifications answer it. Anna's own radio is off.
    a.set_offline(false).unwrap();
    silent(&radios[0]).await;
    a.send_text(at_a, "по кусочкам").unwrap();
    a.send_media(at_a, vec![7; 30_000], Kind::Voice { ms: 500 }).unwrap();
    by_pieces(&a, &radios[0], &radios[1]).await;
    until("by pieces", || has(&b, at_b, "по кусочкам")).await;

    // The mode is off: advertising and searching stop.
    for c in [&a, &b] {
        c.set_offline(false).unwrap();
    }
    for t in anew {
        tokio::time::timeout(Duration::from_secs(10), t).await.unwrap().unwrap().unwrap();
    }
    until("the radio is silent", || whole.iter().all(|c| c.status().nearby == 0)).await;
    if whole.is_some() {
        silent(&default).await;
    }
    drop(whole);
    runs.iter().for_each(tokio::task::JoinHandle::abort);
    drop((a, b));
    std::fs::remove_dir_all(dir).unwrap();
}
