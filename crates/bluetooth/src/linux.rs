//! BlueZ: it hears and is heard, calls and answers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bluer::adv::{Advertisement, Type};
use bluer::gatt::local::{
    Application, Characteristic, CharacteristicControlEvent, CharacteristicControlHandle,
    CharacteristicNotify, CharacteristicNotifyMethod, CharacteristicWrite,
    CharacteristicWriteMethod, Service, characteristic_control,
};
use bluer::gatt::{CharacteristicReader, CharacteristicWriter};
use bluer::l2cap::{SocketAddr, Stream, StreamListener};
use bluer::{Adapter, AdapterEvent, Address, DiscoveryFilter, DiscoveryTransport, Uuid};
use futures_util::StreamExt;
use futures_util::stream::pending;
use msgr_core::client::Client;
use msgr_core::nearby::{Near, PeerId};
use tokio::task::JoinSet;

use crate::pieces::{PIPE, Pieces, Says, exchange};
use crate::{CONNECT, SERVICE, parse, session};

const ID: Uuid = Uuid::from_u128(SERVICE);
/// A search silent for so long may have stopped without telling us.
const GAP: Duration = Duration::from_secs(20);
const MAX_SESSIONS: usize = 3;

/// Runs while the mode without internet is on. With no adapter it waits for one to appear.
pub async fn run(client: Arc<Client>) {
    loop {
        if client.offline().unwrap_or(false)
            && let Ok(session) = bluer::Session::new().await
            && let Ok(adapter) = session.default_adapter().await
        {
            let _ = serve(&client, &adapter).await;
        }
        client.woken(Duration::from_secs(10)).await;
    }
}

/// Advertises itself, looks for neighbours and exchanges with them while the mode is on.
pub async fn serve(client: &Arc<Client>, adapter: &Adapter) -> bluer::Result<()> {
    adapter.set_powered(true).await?;
    let own_type = adapter.address_type().await?;
    let listener =
        StreamListener::bind(SocketAddr::new(adapter.address().await?, own_type, 0)).await?;
    let psm = listener.as_ref().local_addr()?.psm;
    let own = client.nearby_name().map_err(std::io::Error::other)?;
    let advertisement = Advertisement {
        advertisement_type: Type::Peripheral,
        service_data: [(ID, [&own[..], &psm.to_be_bytes()].concat())].into(),
        discoverable: Some(true),
        ..Default::default()
    };
    let _advertised = adapter.advertise(advertisement).await?;
    let (mut asked, pipe) = characteristic_control();
    // Without it the others still find us.
    let mut served = adapter.serve_gatt_application(offer(pipe)).await.ok();
    let mut waiting: Vec<CharacteristicWriter> = Vec::new();
    let filter = DiscoveryFilter {
        transport: DiscoveryTransport::Le,
        duplicate_data: true,
        ..Default::default()
    };
    adapter.set_discovery_filter(filter).await?;

    let mut check = tokio::time::interval(Duration::from_secs(2));
    let mut sessions = JoinSet::new();
    let mut found = adapter.discover_devices_with_changes().await?.boxed();
    let mut heard = Instant::now();
    // The name has changed: it goes on the air anew, as soon as the conversations are over. No new ones begin.
    let mut old = false;
    let mut stuck = false;
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !client.offline().unwrap_or(false) {
                    return Ok(());
                }
                old = client.nearby_name().is_ok_and(|name| name != own);
                if old && sessions.is_empty() {
                    return Ok(());
                }
                // Here and not at once: whoever does it on purpose must not keep us busy with it.
                if stuck && sessions.is_empty() {
                    drop(served);
                    waiting.clear();
                    let (control, pipe) = characteristic_control();
                    asked = control;
                    served = adapter.serve_gatt_application(offer(pipe)).await.ok();
                    stuck = served.is_none();
                }
                // BlueZ 5.82 could not stop a search because of a connection being started, and since then it believes
                // that it is searching while the radio is silent. Only a new search helps.
                if sessions.is_empty() && heard.elapsed() > GAP {
                    drop(found);
                    found = adapter.discover_devices_with_changes().await?.boxed();
                    heard = Instant::now();
                }
            }
            Some(ended) = sessions.join_next() => {
                // BlueZ up to 5.86 keeps the piece of whoever left before our answer, and then asks about nobody else. Only
                // a service registered anew helps.
                stuck |= ended.unwrap_or(false);
                if !client.offline().unwrap_or(false) {
                    return Ok(());
                }
                if sessions.is_empty() {
                    found = adapter.discover_devices_with_changes().await?.boxed();
                    heard = Instant::now();
                }
            }
            // We start one connection at a time: with cheap adapters the second breaks the first.
            event = found.next(), if sessions.is_empty() && !old => {
                let Some(event) = event else { return Ok(()) };
                let AdapterEvent::DeviceAdded(address) = event else { continue };
                heard = Instant::now();
                let Some((peer, to)) = neighbour(adapter, address).await else { continue };
                if client.hears(Near::Bluetooth, peer) {
                    // While a search is on, the kernel starts no connections.
                    found = pending().boxed();
                    let client = client.clone();
                    sessions.spawn(async move {
                        meet(client, to).await;
                        false
                    });
                }
            }
            // Whoever has come is answered at once, even while we are calling: they may be the very
            // one we call, and each would wait for the other.
            got = listener.accept(), if sessions.len() < MAX_SESSIONS && !old => {
                // A listener that fails is replaced by `run`: a loop over errors would eat the processor.
                let (stream, _) = got?;
                found = pending().boxed();
                let client = client.clone();
                sessions.spawn(async move {
                    session(client, stream, false).await;
                    false
                });
            }
            // Windows comes this way. First it asks to be told, then it writes. Heard even when there is no room: every
            // event holds a descriptor.
            Some(event) = asked.next() => {
                let room = sessions.len() < MAX_SESSIONS && !old;
                match event {
                    CharacteristicControlEvent::Notify(ours) => {
                        waiting.retain(|other| other.device_address() != ours.device_address());
                        if room {
                            waiting.truncate(MAX_SESSIONS);
                            waiting.insert(0, ours);
                        }
                    }
                    CharacteristicControlEvent::Write(asks) => {
                        // Never refused: BlueZ 5.82 keeps the pieces that have come meanwhile, and after a refusal asks
                        // about nobody else. A closed end empties that.
                        let Ok(theirs) = asks.accept() else { continue };
                        let from = theirs.device_address();
                        let at = waiting.iter().position(|ours| ours.device_address() == from);
                        let Some(at) = at.filter(|_| room) else {
                            sessions.spawn(async move { first(&theirs).await.is_none() });
                            continue;
                        };
                        let ours = waiting.remove(at);
                        found = pending().boxed();
                        let mtu = theirs.mtu().min(ours.mtu());
                        let client = client.clone();
                        sessions.spawn(async move {
                            let Some(piece) = first(&theirs).await else { return true };
                            exchange(client, Theirs(Some(piece), theirs), ours, mtu, false).await;
                            false
                        });
                    }
                }
            }
        }
    }
}

/// They wrote before we were asked about them, so a piece comes at once. None if they have hung up instead.
async fn first(theirs: &CharacteristicReader) -> Option<Vec<u8>> {
    let piece = tokio::time::timeout(CONNECT, theirs.recv()).await.ok()?.ok()?;
    (!piece.is_empty()).then_some(piece)
}

fn offer(control_handle: CharacteristicControlHandle) -> Application {
    let write = CharacteristicWrite {
        write_without_response: true,
        method: CharacteristicWriteMethod::Io,
        ..Default::default()
    };
    let notify = CharacteristicNotify {
        notify: true,
        method: CharacteristicNotifyMethod::Io,
        ..Default::default()
    };
    let pipe = Characteristic {
        uuid: Uuid::from_u128(PIPE),
        write: Some(write),
        notify: Some(notify),
        control_handle,
        ..Default::default()
    };
    let service =
        Service { uuid: ID, primary: true, characteristics: vec![pipe], ..Default::default() };
    Application { services: vec![service], ..Default::default() }
}

/// With the piece that has been read already.
struct Theirs(Option<Vec<u8>>, CharacteristicReader);

impl Pieces for Theirs {
    async fn hear(&mut self) -> Option<Vec<u8>> {
        if self.0.is_some() { self.0.take() } else { self.1.recv().await.ok() }
    }
}

impl Says for CharacteristicWriter {
    async fn say(&mut self, piece: &[u8]) -> bool {
        self.send(piece).await.is_ok()
    }
}

async fn neighbour(adapter: &Adapter, address: Address) -> Option<(PeerId, SocketAddr)> {
    let device = adapter.device(address).ok()?;
    let data = device.service_data().await.ok()??;
    let (peer, psm) = parse(data.get(&ID)?)?;
    Some((peer, SocketAddr::new(address, device.address_type().await.ok()?, psm)))
}

async fn meet(client: Arc<Client>, to: SocketAddr) {
    if let Ok(Ok(stream)) = tokio::time::timeout(CONNECT, connect(to)).await {
        session(client, stream, true).await;
    }
}

/// `bluer` 0.17 reports success while the connection is still being established: we wait for the kernel to confirm it.
async fn connect(to: SocketAddr) -> std::io::Result<Stream> {
    let stream = Stream::connect(to).await?;
    while stream.as_ref().send_mtu().is_err() {
        // Refused or gone: only then it has no other end any more.
        stream.peer_addr()?;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(stream)
}
