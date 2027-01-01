//! §11: exchange on the local network. A beacon once in a few seconds, exchange over TCP.
//! Runs only while the no-internet mode is on: everyone around sees the beacon.
//! shortcut: IPv4 only, extend when networks without it appear.

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use msgr_net::wire::Reader;
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UdpSocket};
use tokio::task::{Id, JoinSet};

use crate::client::Client;
use crate::nearby::{Near, PeerId};

const MAGIC: &[u8; 6] = b"MSGRL1";
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 77, 83, 71);
const BEACON: Duration = Duration::from_secs(4);
/// So long after a beacon its phone may be come to without waiting for the next one, and so many are remembered.
const FRESH: Duration = Duration::from_secs(12);
const HEARD: usize = 512;
const ADDRESSES: usize = 4;
/// News may come right after a visit, and between two visits there is a pause: a little later we look once more.
const AGAIN: Duration = Duration::from_millis(1200);
const SESSION: Duration = Duration::from_secs(120);
const CALLS: usize = 4;
const GUESTS: usize = 8;

pub(crate) async fn run(client: &Arc<Client>) {
    loop {
        let woken = client.wake.notified();
        // shortcut: on iOS only programs with Apple's permission for multicast find neighbours in a network, and the others only make
        // the system ask the person in vain. Take the condition away once we have that permission.
        let on = !cfg!(target_os = "ios") && client.offline().unwrap_or(false);
        if on {
            // No network or the port is taken: we try again after a pause.
            let _ = serve(client).await;
        }
        client.count_nearby();
        // Switching it on wakes us as well.
        client.rest(woken, Duration::from_secs(if on { 5 } else { 60 })).await;
    }
}

fn beacon_socket(port: u16) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Two copies of the program on one computer must both hear the same port.
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    let s = UdpSocket::from_std(s.into())?;
    s.set_broadcast(true)?;
    Ok(s)
}

/// Our address in a network of a home, an office or a shared phone.
struct Home {
    ip: Ipv4Addr,
    mask: Ipv4Addr,
    interface: String,
    /// The number of the interface, where it is needed.
    index: Option<std::num::NonZeroU32>,
}

impl Home {
    fn has(&self, who: Ipv4Addr) -> bool {
        self.ip & self.mask == who & self.mask
    }

    /// With a VPN on, the system could send even to a neighbour through it.
    fn bind(&self, socket: &SockRef<'_>) -> std::io::Result<()> {
        // Before Linux 5.7 this needs rights we do not have, and then all goes as the system decides.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let _ = socket.bind_device(Some(self.interface.as_bytes()));
        #[cfg(target_vendor = "apple")]
        socket.bind_device_by_index_v4(self.index)?;
        // Windows sends by the interface whose address the socket has.
        #[cfg(windows)]
        if !socket.local_addr().is_ok_and(|at| at.as_socket().is_some_and(|at| at.port() > 0)) {
            socket.bind(&SocketAddr::from((self.ip, 0)).into())?;
        }
        // Every system asks for its own of these.
        let _ = (socket, &self.interface, self.index);
        Ok(())
    }
}

/// The beacon says that this program is here, so it never goes to a provider, into a mobile network or a VPN. Those
/// give out private addresses too, and only the usual names of their interfaces tell them apart.
/// shortcut: a hall that hands out public addresses is left out, ask the person when somebody needs it.
fn homes() -> Vec<Home> {
    addresses()
        .into_iter()
        // Two copies on one computer hear each other through the loopback.
        .filter(|h| h.ip.is_loopback() || h.ip.is_private() || h.ip.is_link_local())
        // A network of one address is a tunnel, whatever it is called.
        .filter(|h| h.mask != Ipv4Addr::BROADCAST)
        .collect()
}

#[cfg(not(windows))]
fn addresses() -> Vec<Home> {
    let all = if_addrs::get_if_addrs().unwrap_or_default().into_iter();
    // A VPN may look like an Ethernet card and have any name, but the system knows that a program stands behind it.
    let made_up = |name: &str| {
        cfg!(target_os = "linux")
            && std::path::Path::new("/sys/class/net").join(name).join("tun_flags").exists()
    };
    all.filter(|i| !i.is_p2p() && local(&i.name, cfg!(target_os = "android")))
        .filter(|i| !made_up(&i.name))
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(own) => Some(Home {
                ip: own.ip,
                mask: own.netmask,
                index: i.index.and_then(std::num::NonZeroU32::new),
                interface: i.name,
            }),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect()
}

/// The name of an adapter is translated and may be changed, so here its kind and the words of its maker decide.
#[cfg(windows)]
fn addresses() -> Vec<Home> {
    use ipconfig::IfType::{EthernetCsmacd, Ieee80211, SoftwareLoopback};
    let mut homes = Vec::new();
    for adapter in ipconfig::get_adapters().unwrap_or_default() {
        let kind = adapter.if_type();
        // A card without a cable keeps its address.
        if adapter.oper_status() != ipconfig::OperStatus::IfOperStatusUp {
            continue;
        }
        if kind != SoftwareLoopback
            && (!matches!(kind, EthernetCsmacd | Ieee80211) || !real(adapter.description()))
        {
            continue;
        }
        for ip in adapter.ip_addresses() {
            let IpAddr::V4(ip) = *ip else { continue };
            // The list holds the network, and also our own address and the one of everybody as networks of one.
            let masks = adapter.prefixes().iter().filter_map(|(net, bits)| {
                let IpAddr::V4(net) = *net else { return None };
                let mask = u32::MAX.checked_shl(32_u32.checked_sub(*bits)?).unwrap_or(0);
                let mask = Ipv4Addr::from_bits(mask);
                (*bits < 32 && net & mask == ip & mask).then_some(mask)
            });
            let mask = masks.max().unwrap_or(Ipv4Addr::BROADCAST);
            homes.push(Home { ip, mask, interface: adapter.friendly_name().into(), index: None });
        }
    }
    homes
}

/// A VPN calls itself a network card, and only the words of its maker give it away.
#[cfg(any(windows, test))]
fn real(maker: &str) -> bool {
    let maker = maker.to_lowercase();
    // The hotspot of Windows itself and the network of its own virtual machines.
    ["wi-fi direct", "hyper-v"].iter().any(|word| maker.contains(word))
        || !["virtual", "tap", "tunnel", "vpn", "wintun", "wireguard", "mobile", "cellular"]
            .iter()
            .any(|word| maker.contains(word))
}

#[cfg(any(not(windows), test))]
/// A phone names its mobile networks as its maker likes, and its Wi-Fi, cable and shared networks always the same way.
fn local(interface: &str, phone: bool) -> bool {
    let interface = interface.to_lowercase();
    let known = |names: &[&str]| names.iter().any(|name| interface.starts_with(name));
    if phone {
        known(&[
            "lo", "wlan", "swlan", "ap", "softap", "p2p", "eth", "rndis", "usb", "ncm", "bt-pan",
        ])
    } else {
        // `ww` is every modem of systemd, and a VPN puts its own name before `tap`.
        !known(&["rmnet", "ccmni", "ww", "pdp", "ppp", "utun", "zt", "zerotier", "tailscale"])
            && !["tap", "vpn"].iter().any(|word| interface.contains(word))
    }
}

fn close(homes: &[Home], who: IpAddr) -> bool {
    matches!(who, IpAddr::V4(who) if homes.iter().any(|h| h.has(who)))
}

/// The system would send to 255.255.255.255 only where the internet is, and the neighbours may be in another
/// network. An interface does not always know this address itself, and a network of one or two has none.
fn broadcast(ip: Ipv4Addr, mask: Ipv4Addr) -> Option<Ipv4Addr> {
    let to = ip | !mask;
    (to != ip && (!mask).to_bits() > 1).then_some(to)
}

/// By address, and through a socket of its own: without the internet the system knows no "main" interface and
/// refuses, and two networks may have the same addresses.
async fn shout(home: &Home, beacon: &[u8], port: u16) -> std::io::Result<()> {
    let socket = UdpSocket::bind((home.ip, 0)).await?;
    home.bind(&SockRef::from(&socket))?;
    socket.set_broadcast(true)?;
    SockRef::from(&socket).set_multicast_if_v4(&home.ip)?;
    for to in [GROUP].into_iter().chain(broadcast(home.ip, home.mask)) {
        let _ = socket.send_to(beacon, (to, port)).await;
    }
    Ok(())
}

pub fn parse(packet: &[u8]) -> Option<(PeerId, u16)> {
    let mut r = Reader::new(packet);
    if r.take(6).ok()? != MAGIC {
        return None;
    }
    let peer = (r.array().ok()?, r.u16().ok()?);
    r.end().ok()?;
    Some(peer)
}

async fn serve(client: &Arc<Client>) -> std::io::Result<()> {
    let port = client.options.lan_port;
    let socket = beacon_socket(port)?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let tcp = listener.local_addr()?.port().to_be_bytes();
    let mut tick = tokio::time::interval(BEACON);
    // Those we call and those who come have places of their own: neither can crowd out the other.
    let (mut calls, mut guests) = (Sessions::default(), Sessions::default());
    let name = client.nearby_name().map_err(std::io::Error::other)?;
    let mut near = homes();
    let mut heard = HashMap::<PeerId, Addresses>::new();
    let mut buf = [0; 64];
    let mut look = tokio::time::Instant::now();
    // The same port under two names would tell that both are us: nothing new begins, and `run` takes another port.
    let renamed = || client.nearby_name().is_ok_and(|now| now != name);
    loop {
        let news = tokio::time::timeout_at(look, client.wake.notified());
        tokio::select! {
            news = news => {
                look = tokio::time::Instant::now() + if news.is_ok() { AGAIN } else { SESSION };
                if !renamed() {
                    for (peer, at) in &mut heard {
                        call(client, &mut calls, *peer, at);
                    }
                }
            }
            _ = tick.tick() => {
                if !client.offline().unwrap_or(false) {
                    return Ok(());
                }
                client.count_nearby();
                if renamed() {
                    if calls.with.is_empty() && guests.with.is_empty() {
                        return Ok(());
                    }
                    continue;
                }
                let beacon = [&MAGIC[..], &name, &tcp].concat();
                near = homes();
                heard.retain(|_, at| {
                    at.retain(|(to, when)| when.elapsed() < FRESH && close(&near, to.ip()));
                    !at.is_empty()
                });
                for home in &near {
                    // Joined already is an error too: a shared Wi-Fi comes and goes.
                    let _ = socket.join_multicast_v4(GROUP, home.ip);
                    let _ = shout(home, &beacon, port).await;
                }
            }
            got = socket.recv_from(&mut buf) => {
                // Windows says "too long" (10040) where others cut the packet: a stranger must not stop us with it.
                if got.as_ref().is_err_and(|e| cfg!(windows) && e.raw_os_error() == Some(10040)) {
                    continue;
                }
                // `run` replaces a broken socket: a loop on the error would take the whole processor.
                let (n, from) = got?;
                let Some((peer, tcp)) = parse(buf.get(..n).unwrap_or_default()) else { continue };
                let from = from.ip();
                if !close(&near, from) || renamed() {
                    continue;
                }
                // Invented names may fill the list, and a real neighbour is still called.
                let mut unlisted = Addresses::new();
                let room = heard.len() < HEARD || heard.contains_key(&peer);
                let at = if room { heard.entry(peer).or_default() } else { &mut unlisted };
                note(at, SocketAddr::from((from, tcp)));
                call(client, &mut calls, peer, at);
            }
            got = listener.accept() => {
                let (stream, from) = got?;
                if close(&near, from.ip()) && guests.free(from.ip(), GUESTS) && !renamed() {
                    guests.start(from.ip(), session(client.clone(), stream, false));
                }
            }
            Some(()) = calls.ended() => {}
            Some(()) = guests.ended() => {}
        }
    }
}

/// Where a neighbour is heard, the next address to try first. In two networks with us it has two, and one of them may
/// let beacons through and calls not.
type Addresses = VecDeque<(SocketAddr, Instant)>;

fn note(at: &mut Addresses, to: SocketAddr) {
    match at.iter_mut().find(|(known, _)| known.ip() == to.ip()) {
        Some(known) => *known = (to, Instant::now()),
        None => {
            // Last: an address that comes and goes must not push the others back each time.
            if at.len() >= ADDRESSES {
                at.pop_front();
            }
            at.push_back((to, Instant::now()));
        }
    }
}

fn call(client: &Arc<Client>, calls: &mut Sessions, peer: PeerId, at: &mut Addresses) {
    let ready =
        |(to, when): &(SocketAddr, Instant)| when.elapsed() < FRESH && calls.free(to.ip(), CALLS);
    let Some(next) = at.iter().position(ready) else { return };
    if client.hears(Near::Lan, peer)
        && let Some((to, when)) = at.remove(next)
    {
        calls.start(to.ip(), meet(client.clone(), to));
        at.push_back((to, when));
    }
}

/// One conversation with each address at a time: a slow stranger must not take all the places.
#[derive(Default)]
struct Sessions {
    tasks: JoinSet<()>,
    with: HashMap<Id, IpAddr>,
}

impl Sessions {
    fn free(&self, address: IpAddr, most: usize) -> bool {
        self.with.len() < most && !self.with.values().any(|with| *with == address)
    }

    fn start(&mut self, address: IpAddr, talk: impl Future<Output = ()> + Send + 'static) {
        self.with.insert(self.tasks.spawn(talk).id(), address);
    }

    async fn ended(&mut self) -> Option<()> {
        let id = match self.tasks.join_next_with_id().await? {
            Ok((id, ())) => id,
            Err(e) => e.id(),
        };
        self.with.remove(&id);
        Some(())
    }
}

async fn meet(client: Arc<Client>, to: SocketAddr) {
    let dial = async {
        let socket = TcpSocket::new_v4()?;
        let mut homes = homes();
        // Another copy on this computer: nothing leaves it.
        if !homes.iter().any(|h| h.ip == to.ip()) {
            homes.retain(|h| matches!(to.ip(), IpAddr::V4(who) if h.has(who)));
            // Two of our networks may overlap: the narrower one is where the neighbour is. With none left the network
            // has gone since the beacon, and the system would look for another way.
            let home = homes.iter().max_by_key(|h| h.mask).ok_or(ErrorKind::NetworkUnreachable)?;
            home.bind(&SockRef::from(&socket))?;
        }
        socket.connect(to).await
    };
    if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(5), dial).await {
        session(client, stream, true).await;
    }
}

async fn session(client: Arc<Client>, stream: TcpStream, initiator: bool) {
    let own = stream.local_addr().map(|a| a.ip());
    let line = homes().into_iter().find(|h| own.as_ref().is_ok_and(|ip| *ip == h.ip));
    let line = line.map(|h| h.interface);
    let _ =
        tokio::time::timeout(SESSION, client.sync_over(stream, Near::Lan, line, initiator)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_address_comes_from_the_mask() {
        let at = |ip: [u8; 4], mask: [u8; 4]| broadcast(ip.into(), mask.into());
        assert_eq!(at([10, 78, 3, 1], [255, 255, 255, 0]), Some([10, 78, 3, 255].into()));
        assert_eq!(at([172, 20, 9, 4], [255, 255, 240, 0]), Some([172, 20, 15, 255].into()));
        assert_eq!(at([10, 0, 0, 1], [255; 4]), None);
        assert_eq!(at([10, 0, 0, 0], [255, 255, 255, 254]), None);
    }

    #[test]
    fn only_neighbours_are_close() {
        let (ip, mask) = ([192, 168, 1, 7].into(), [255, 255, 255, 0].into());
        let homes = [Home { ip, mask, interface: "wlan0".into(), index: None }];
        let close = |ip: [u8; 4]| close(&homes, IpAddr::from(ip));
        assert!(close([192, 168, 1, 200]) && !close([192, 168, 2, 200]) && !close([8, 8, 8, 8]));
        assert!(
            super::homes()
                .iter()
                .all(|h| !h.ip.is_unspecified() && !super::close(&[], h.ip.into()))
        );
        assert!(local("wlan1", true) && local("ap0", true) && local("enp3s0", false));
        assert!(!local("rmnet_data0", true) && !local("v4-rmnet0", true) && !local("wwan0", false));
        assert!(!local("tap0", false) && !local("ztabcdefgh", false));
        assert!(!local("zerotier0", false));
        assert!(!local("outline-tap0", false) && !local("wwp0s29u1u4i6", false));
        assert!(local("en0", false) && !local("utun3", false) && !local("tailscale0", false));
        assert!(
            real("Intel(R) Wi-Fi 6 AX201 160MHz") && real("Realtek PCIe GbE Family Controller")
        );
        assert!(real("Microsoft Wi-Fi Direct Virtual Adapter"));
        assert!(!real("TAP-Windows Adapter V9") && !real("WireGuard Tunnel"));
        assert!(!real("Cisco AnyConnect Virtual Miniport Adapter"));
        assert!(!real("Generic Mobile Broadband Adapter"));
    }

    #[tokio::test]
    async fn every_address_of_a_neighbour_gets_its_turn() {
        let (_dir, a, _b) = crate::testkit::setup("addresses");
        let to = |n: u8, port| SocketAddr::from(([127, 0, 0, n], port));
        // The smaller name begins, and it has to be ours.
        let peer = |n: u8| [255, 255, 255, 255, 255, 255, 255, n];
        let called = |calls: &Sessions, n: u8| !calls.free(to(n, 9).ip(), CALLS);
        let (mut calls, mut at) = (Sessions::default(), Addresses::new());
        note(&mut at, to(1, 9));
        note(&mut at, to(2, 9));
        call(&a, &mut calls, peer(0), &mut at);
        assert!(called(&calls, 1) && !called(&calls, 2));
        call(&a, &mut calls, peer(0), &mut at);
        assert!(!called(&calls, 2), "a pause between two visits");
        // Its beacon does not bring back the address that has just been tried, but its port may have changed.
        note(&mut at, to(1, 8));
        assert_eq!(at.iter().map(|(to, _)| *to).collect::<Vec<_>>(), [to(2, 9), to(1, 8)]);
        // The first is still busy: the next one goes instead of it.
        at.rotate_left(1);
        call(&a, &mut calls, peer(1), &mut at);
        assert!(called(&calls, 2));
        for n in 3..9 {
            note(&mut at, to(n, 9));
        }
        assert!(at.len() == ADDRESSES && at[ADDRESSES - 1].0 == to(8, 9));
    }

    #[test]
    fn beacons_are_strict() {
        let good = [&MAGIC[..], &[1; 8], &[0x12, 0x34]].concat();
        assert_eq!(parse(&good), Some(([1; 8], 0x1234)));
        assert_eq!(parse(&good[..15]), None);
        assert_eq!(parse(&[&good[..], &[0]].concat()), None);
        assert_eq!(parse(b"MSGRX1aaaaaaaabb"), None);
    }
}
