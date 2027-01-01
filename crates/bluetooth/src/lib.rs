//! §11: exchange over Bluetooth LE through BlueZ. The advertisement carries the session name and the L2CAP channel number,
//! after that the same stream goes as in the local network.
//! shortcut: the channel number is only in the advertisement; iOS cannot do that, it will need GATT.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bluer::adv::{Advertisement, Type};
use bluer::l2cap::{SocketAddr, Stream, StreamListener};
use bluer::{Adapter, AdapterEvent, Address, DiscoveryFilter, DiscoveryTransport, Uuid};
use futures_util::StreamExt;
use futures_util::stream::pending;
use msgr_core::client::Client;
use msgr_core::nearby::{Near, PeerId};
use tokio::task::JoinSet;

/// A random service UUID: everyone around sees it while the mode is on.
const SERVICE: Uuid = Uuid::from_u128(0x8d0c_41f7_53b2_4e6a_9b1e_f02c_77a6_d354);
/// A search silent for so long may have stopped without telling us.
const GAP: Duration = Duration::from_secs(20);
const CONNECT: Duration = Duration::from_secs(20);
/// The radio is slow: half a megabyte each way may take a minute or two.
const SESSION: Duration = Duration::from_secs(300);
const MAX_SESSIONS: usize = 3;

/// Runs while the mode without internet is on. With no adapter it waits for one to appear.
pub async fn run(client: Arc<Client>) {
    // Bluetooth is switched on together with the mode. Whoever switches it off after that does not want it, and a database that
    // cannot be read for a moment has not switched the mode off.
    let mut was = client.offline().unwrap_or(true);
    loop {
        // Nobody is told of us as long as we do not know that the person wants it.
        let on = client.offline();
        if on == Ok(true)
            && let Ok(session) = bluer::Session::new().await
            && let Ok(adapter) = session.default_adapter().await
        {
            // It took a moment to get here, and the person may have changed their mind.
            let wanted = || client.offline() == Ok(true);
            if !was && wanted() {
                was = true;
                let _ = adapter.set_powered(true).await;
            }
            if adapter.is_powered().await.unwrap_or(false) && wanted() {
                let _ = serve(&client, &adapter).await;
            }
        }
        if on == Ok(false) || client.offline() == Ok(false) {
            was = false;
        }
        client.woken(Duration::from_secs(10)).await;
    }
}

/// The session name and the channel from a neighbour's advertisement.
fn parse(data: &[u8]) -> Option<(PeerId, u16)> {
    let (id, psm) = data.split_first_chunk()?;
    Some((*id, u16::from_be_bytes(psm.try_into().ok()?)))
}

/// Advertises itself, looks for neighbours and exchanges with them while the mode is on.
pub async fn serve(client: &Arc<Client>, adapter: &Adapter) -> bluer::Result<()> {
    let own_type = adapter.address_type().await?;
    let listener =
        StreamListener::bind(SocketAddr::new(adapter.address().await?, own_type, 0)).await?;
    let psm = listener.as_ref().local_addr()?.psm;
    let own = client.nearby_name().map_err(std::io::Error::other)?;
    let advertisement = Advertisement {
        advertisement_type: Type::Peripheral,
        service_data: [(SERVICE, [&own[..], &psm.to_be_bytes()].concat())].into(),
        discoverable: Some(true),
        ..Default::default()
    };
    if client.offline() != Ok(true) {
        return Ok(());
    }
    let _advertised = adapter.advertise(advertisement).await?;
    // Nothing stays on the air once the mode is off, whatever BlueZ is busy with.
    let off = async {
        while client.offline() == Ok(true) {
            client.woken(Duration::from_secs(2)).await;
        }
    };
    tokio::select! {
        biased;
        () = off => Ok(()),
        done = exchange(client, adapter, listener, own) => done,
    }
}

async fn exchange(
    client: &Arc<Client>,
    adapter: &Adapter,
    listener: StreamListener,
    own: PeerId,
) -> bluer::Result<()> {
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
    loop {
        tokio::select! {
            _ = check.tick() => {
                old = client.nearby_name().is_ok_and(|name| name != own);
                if old && sessions.is_empty() {
                    return Ok(());
                }
                // BlueZ 5.82 could not stop a search because of a connection being started, and since then it believes
                // that it is searching while the radio is silent. Only a new search helps.
                if sessions.is_empty() && heard.elapsed() > GAP {
                    drop(found);
                    found = adapter.discover_devices_with_changes().await?.boxed();
                    heard = Instant::now();
                }
            }
            Some(_) = sessions.join_next() => {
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
                    sessions.spawn(meet(client.clone(), to));
                }
            }
            // Whoever has come is answered at once, even while we are calling: they may be the very
            // one we call, and each would wait for the other.
            got = listener.accept(), if sessions.len() < MAX_SESSIONS && !old => {
                // A listener that fails is replaced by `run`: a loop over errors would eat the processor.
                let (stream, _) = got?;
                found = pending().boxed();
                sessions.spawn(session(client.clone(), stream, false));
            }
        }
    }
}

async fn neighbour(adapter: &Adapter, address: Address) -> Option<(PeerId, SocketAddr)> {
    let device = adapter.device(address).ok()?;
    let data = device.service_data().await.ok()??;
    let (peer, psm) = parse(data.get(&SERVICE)?)?;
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

async fn session(client: Arc<Client>, stream: Stream, initiator: bool) {
    let sync = client.sync(stream, Near::Bluetooth, initiator);
    let _ = tokio::time::timeout(SESSION, sync).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_advertisements_are_ignored() {
        assert_eq!(parse(b"abcdefgh\x00\x80"), Some((*b"abcdefgh", 0x80)));
        assert_eq!(parse(b"abcdefgh\x00"), None);
        assert_eq!(parse(b"abcdefgh\x00\x80\x00"), None);
        assert_eq!(parse(b""), None);
    }
}
