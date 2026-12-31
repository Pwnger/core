//! Core Bluetooth. It does not let a program put service data on the air, so nobody hears a Mac: it hears the others and
//! always calls them itself.
//! shortcut: two Macs do not find each other this way, that needs the exchange over GATT; they have the local network.

// The interface of the system is in Objective-C. Every block says why it is sound.
#![allow(unsafe_code)]

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchRetained};
use msgr_core::client::Client;
use msgr_core::nearby::{Near, PeerId};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_bluetooth::{
    CBAdvertisementDataIsConnectable, CBAdvertisementDataServiceDataKey, CBCentralManager,
    CBCentralManagerDelegate, CBCentralManagerScanOptionAllowDuplicatesKey, CBL2CAPChannel,
    CBManagerState, CBPeripheral, CBPeripheralDelegate, CBUUID,
};
use objc2_foundation::{
    NSData, NSDate, NSDefaultRunLoopMode, NSDictionary, NSError, NSInputStream, NSNumber, NSObject,
    NSObjectProtocol, NSOutputStream, NSRunLoop, NSStreamStatus, NSString,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use crate::{CONNECT, SERVICE, parse, session};

/// Our goodbye may still be on its way: hanging up at once would cut it off.
const LINGER: Duration = Duration::from_secs(3);

/// An object of the system on its way between threads.
struct Ours<T>(Retained<T>);

// SAFETY: counting the owners is atomic. Core Bluetooth itself is only called from `Radio::queue`, and the ends of a channel
// from the one thread that carries its bytes.
unsafe impl<T> Send for Ours<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for Ours<T> {}

impl<T: objc2::Message> Clone for Ours<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// What the system calls a device.
type Name = [u8; 16];

fn named(device: &CBPeripheral) -> Name {
    // SAFETY: a constant of the object.
    unsafe { device.identifier() }.as_bytes()
}

struct Neighbour {
    device: Ours<CBPeripheral>,
    name: PeerId,
    psm: u16,
}

/// What comes of a call.
enum Step {
    Connected,
    Open(Ours<CBL2CAPChannel>),
    Gone,
}

struct Told {
    heard: mpsc::Sender<Neighbour>,
    steps: mpsc::UnboundedSender<(Name, Step)>,
}

define_class!(
    // SAFETY: NSObject has no demands on its subclasses, and `Ears` has no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Told]
    struct Ears;

    // SAFETY: nothing to keep.
    unsafe impl NSObjectProtocol for Ears {}

    // SAFETY: the names and the arguments are those of the protocol.
    unsafe impl CBCentralManagerDelegate for Ears {
        #[unsafe(method(centralManagerDidUpdateState:))]
        fn state(&self, central: &CBCentralManager) {
            listen(central);
        }

        #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
        fn found(
            &self,
            _: &CBCentralManager,
            device: &CBPeripheral,
            data: &NSDictionary<NSString, AnyObject>,
            _: &NSNumber,
        ) {
            if let Some((name, psm)) = beacon(data) {
                let device = Ours(objc2::Message::retain(device));
                // Whoever is not heard now is heard again within a second.
                let _ = self.ivars().heard.try_send(Neighbour { device, name, psm });
            }
        }

        #[unsafe(method(centralManager:didConnectPeripheral:))]
        fn connected(&self, _: &CBCentralManager, device: &CBPeripheral) {
            self.tell(device, Step::Connected);
        }

        #[unsafe(method(centralManager:didFailToConnectPeripheral:error:))]
        fn failed(&self, _: &CBCentralManager, device: &CBPeripheral, _: Option<&NSError>) {
            self.tell(device, Step::Gone);
        }

        #[unsafe(method(centralManager:didDisconnectPeripheral:error:))]
        fn gone(&self, _: &CBCentralManager, device: &CBPeripheral, _: Option<&NSError>) {
            self.tell(device, Step::Gone);
        }
    }

    // SAFETY: the name and the arguments are those of the protocol.
    unsafe impl CBPeripheralDelegate for Ears {
        #[unsafe(method(peripheral:didOpenL2CAPChannel:error:))]
        fn opened(
            &self,
            device: &CBPeripheral,
            channel: Option<&CBL2CAPChannel>,
            _: Option<&NSError>,
        ) {
            let channel = channel.map(|c| Step::Open(Ours(objc2::Message::retain(c))));
            self.tell(device, channel.unwrap_or(Step::Gone));
        }
    }
);

impl Ears {
    fn new(told: Told) -> Retained<Self> {
        let new = Self::alloc().set_ivars(told);
        // SAFETY: `init` of NSObject.
        unsafe { msg_send![super(new), init] }
    }

    fn tell(&self, device: &CBPeripheral, step: Step) {
        let _ = self.ivars().steps.send((named(device), step));
    }
}

/// Only on the queue of the manager. While Bluetooth is off, nothing: its return calls this again.
fn listen(central: &CBCentralManager) {
    // SAFETY: the option takes a number.
    unsafe {
        if central.state() != CBManagerState::PoweredOn {
            return;
        }
        let often: &AnyObject = &NSNumber::new_bool(true);
        let how =
            NSDictionary::from_slices(&[CBCentralManagerScanOptionAllowDuplicatesKey], &[often]);
        // Everyone: Apple says nothing of finding by a service that is only in the service data.
        central.scanForPeripheralsWithServices_options(None, Some(&how));
    }
}

fn beacon(data: &NSDictionary<NSString, AnyObject>) -> Option<(PeerId, u16)> {
    // SAFETY: a constant of the system.
    let open = data.objectForKey(unsafe { CBAdvertisementDataIsConnectable });
    if open.is_some_and(|o| o.downcast_ref::<NSNumber>().is_some_and(|open| !open.as_bool())) {
        return None;
    }
    // SAFETY: a constant of the system.
    let all = data.objectForKey(unsafe { CBAdvertisementDataServiceDataKey })?;
    let all = all.downcast_ref::<NSDictionary>()?;
    let service = NSData::with_bytes(&SERVICE.to_be_bytes());
    // SAFETY: sixteen bytes are a UUID.
    let service = unsafe { CBUUID::UUIDWithData(&service) };
    // SAFETY: any object may be asked for; what comes back is checked.
    let ours = unsafe { all.objectForKey_unchecked(&service) }?;
    parse(&ours.downcast_ref::<NSData>()?.to_vec())
}

struct Radio {
    central: Ours<CBCentralManager>,
    ears: Ours<Ears>,
    queue: DispatchRetained<DispatchQueue>,
}

impl Radio {
    /// The first one makes macOS ask the person whether the program may use Bluetooth.
    fn new(told: Told) -> Self {
        let (ears, queue) = (Ears::new(told), DispatchQueue::new("pwnger.bluetooth", None));
        let listener = ProtocolObject::from_ref(&*ears);
        let new = CBCentralManager::alloc();
        // SAFETY: the queue is serial, and the manager lives no longer than its listener: see `Drop`.
        let central =
            unsafe { CBCentralManager::initWithDelegate_queue(new, Some(listener), Some(&queue)) };
        Self { central: Ours(central), ears: Ours(ears), queue }
    }

    fn order(&self, what: impl FnOnce(&CBCentralManager, &Ears) + Send + 'static) {
        let (central, ears) = (self.central.clone(), self.ears.clone());
        self.queue.exec_async(move || {
            let (central, ears) = (central, ears);
            what(&central.0, &ears.0);
        });
    }

    async fn call(
        &self,
        to: &Neighbour,
        steps: &mut mpsc::UnboundedReceiver<(Name, Step)>,
    ) -> Option<Ours<CBL2CAPChannel>> {
        // What is left of an earlier call to the same one.
        while steps.try_recv().is_ok() {}
        let (device, name) = (to.device.clone(), named(&to.device.0));
        // SAFETY: on the queue of the manager.
        self.order(move |central, _| unsafe {
            let device = device;
            // Listening to everybody takes the air and the battery, and nobody else is called meanwhile.
            central.stopScan();
            central.connectPeripheral_options(&device.0, None);
        });
        loop {
            let (whose, step) = steps.recv().await?;
            // The end of the call before may come late.
            if whose != name {
                continue;
            }
            match step {
                Step::Connected => {
                    let (device, psm) = (to.device.clone(), to.psm);
                    // SAFETY: on the queue of the manager, and the listener outlives the call.
                    self.order(move |_, ears| unsafe {
                        let device = device;
                        device.0.setDelegate(Some(ProtocolObject::from_ref(ears)));
                        device.0.openL2CAPChannel(psm);
                    });
                }
                Step::Open(channel) => return Some(channel),
                Step::Gone => return None,
            }
        }
    }
}

/// A call from its beginning to its end, whichever that is: even the mode switched off in the middle of it hangs up.
struct Call<'a>(&'a Radio, Ours<CBPeripheral>);

impl Drop for Call<'_> {
    fn drop(&mut self) {
        let device = self.1.clone();
        // SAFETY: on the queue of the manager.
        self.0.order(move |central, _| unsafe {
            let device = device;
            // Also takes back a call that has not got through: the system itself would try for ever.
            central.cancelPeripheralConnection(&device.0);
            listen(central);
        });
    }
}

impl Drop for Radio {
    fn drop(&mut self) {
        // SAFETY: on the queue of the manager.
        self.order(|central, _| unsafe {
            central.stopScan();
            central.setDelegate(None);
        });
    }
}

/// Runs while the mode without internet is on.
pub async fn run(client: Arc<Client>) {
    loop {
        if client.offline().unwrap_or(false) {
            tokio::select! {
                () = switched_off(&client) => {}
                () = serve(&client) => {}
            }
        }
        client.woken(Duration::from_secs(10)).await;
    }
}

async fn switched_off(client: &Client) {
    while client.offline().unwrap_or(false) {
        client.woken(Duration::from_secs(2)).await;
    }
}

/// Hears neighbours and calls them, one at a time.
/// shortcut: a neighbour who answers slowly under ever new names keeps the others waiting, up to `SESSION` each time. Linux
/// has the same limit for its calls but can be called itself: lift it here when a Mac can be called too.
async fn serve(client: &Arc<Client>) {
    let (heard, mut neighbours) = mpsc::channel(16);
    let (tell, mut steps) = mpsc::unbounded_channel();
    let radio = Radio::new(Told { heard, steps: tell });
    while let Some(to) = neighbours.recv().await {
        if !client.hears(Near::Bluetooth, to.name) {
            continue;
        }
        let call = Call(&radio, to.device.clone());
        if let Ok(Some(channel)) = timeout(CONNECT, radio.call(&to, &mut steps)).await {
            talk(client.clone(), channel).await;
        }
        drop(call);
        // They have waited for the end of the conversation: the channel may be another one by now.
        while neighbours.try_recv().is_ok() {}
    }
}

/// Core Bluetooth gives a pair of streams that want a thread with a run loop. It carries the bytes between them and a socket.
async fn talk(client: Arc<Client>, channel: Ours<CBL2CAPChannel>) -> Option<()> {
    let (ours, theirs) = UnixStream::pair().ok()?;
    ours.set_nonblocking(true).ok()?;
    theirs.set_nonblocking(true).ok()?;
    let stream = tokio::net::UnixStream::from_std(ours).ok()?;
    let (over, ended) = oneshot::channel::<()>();
    let carrier = std::thread::Builder::new().name("bluetooth".into());
    carrier
        .spawn(move || {
            let channel = channel;
            // SAFETY: the channel is open, and its ends are used only here.
            let ends = unsafe { (channel.0.inputStream(), channel.0.outputStream()) };
            if let (Some(from), Some(to)) = ends {
                carry(&from, &to, &theirs, &over);
            }
        })
        .ok()?;
    session(client, stream, true).await;
    // Dropped here, or with the whole talk when the mode is switched off, `ended` lets the thread go, stuck or not.
    let _ = timeout(LINGER, ended).await;
    Some(())
}

fn carry(
    from: &NSInputStream,
    to: &NSOutputStream,
    socket: &UnixStream,
    over: &oneshot::Sender<()>,
) {
    let here = NSRunLoop::currentRunLoop();
    // SAFETY: a constant of the system; this thread owns both ends and the run loop.
    let mode = unsafe {
        from.scheduleInRunLoop_forMode(&here, NSDefaultRunLoopMode);
        to.scheduleInRunLoop_forMode(&here, NSDefaultRunLoopMode);
        NSDefaultRunLoopMode
    };
    from.open();
    to.open();
    let mut pump = Pump { from, to, socket, inward: vec![], outward: vec![], over: false };
    while !over.is_closed()
        && let Some(moved) = autoreleasepool(|_| pump.turn())
    {
        // shortcut: what we send waits up to 10 ms, for the run loop does not see the socket. A source of its own would,
        // if the radio ever becomes faster than that.
        let soon = || NSDate::dateWithTimeIntervalSinceNow(0.01);
        if !moved && !autoreleasepool(|_| here.runMode_beforeDate(mode, &soon())) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    from.close();
    to.close();
}

/// Neither side is ever waited for: a blocking read of such a stream is documented nowhere.
struct Pump<'a> {
    from: &'a NSInputStream,
    to: &'a NSOutputStream,
    socket: &'a UnixStream,
    inward: Vec<u8>,
    outward: Vec<u8>,
    /// Our side has nothing more to say.
    over: bool,
}

impl Pump<'_> {
    /// Whether anything has moved, or `None` when all is over.
    fn turn(&mut self) -> Option<bool> {
        let (mut buf, mut socket, mut moved) = ([0; 4096], self.socket, false);
        let ended =
            |s| [NSStreamStatus::AtEnd, NSStreamStatus::Closed, NSStreamStatus::Error].contains(&s);
        if self.inward.is_empty() {
            if self.from.hasBytesAvailable() {
                // SAFETY: it writes no more than `buf.len()` bytes into `buf`.
                let n =
                    unsafe { self.from.read_maxLength(NonNull::from(&mut buf).cast(), buf.len()) };
                // Nothing where something was promised is the end, less is an error.
                let some = usize::try_from(n).ok().filter(|n| *n > 0)?;
                self.inward.extend(buf.get(..some)?);
            } else if ended(self.from.streamStatus()) {
                return None;
            }
        }
        if !self.inward.is_empty() {
            match socket.write(&self.inward) {
                Ok(n) => moved = self.inward.drain(..n).count() > 0,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                // The session is over: nobody needs the rest.
                Err(_) => self.inward.clear(),
            }
        }
        if self.outward.is_empty() && !self.over {
            match socket.read(&mut buf) {
                Ok(n) if n > 0 => self.outward.extend(buf.get(..n)?),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                _ => self.over = true,
            }
        }
        if !self.outward.is_empty() && self.to.hasSpaceAvailable() {
            let all = NonNull::from(self.outward.as_slice()).cast();
            // SAFETY: it only reads `outward`, no more than its length.
            let n = unsafe { self.to.write_maxLength(all, self.outward.len()) };
            moved |= self.outward.drain(..usize::try_from(n).ok()?).count() > 0;
        }
        (!ended(self.to.streamStatus())).then_some(moved)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Instant;

    use objc2_foundation::NSStream;

    use super::*;

    /// The system's own pair of streams in place of a radio: what is written into the one comes out of the other.
    fn bound() -> (Retained<NSInputStream>, Retained<NSOutputStream>) {
        let (mut from, mut to) = (None, None);
        NSStream::getBoundStreamsWithBufferSize_inputStream_outputStream(
            1000,
            Some(&mut from),
            Some(&mut to),
        );
        (from.unwrap(), to.unwrap())
    }

    /// `carry` with one who lets it go after `patience`. Says how long it took.
    fn within(
        patience: Duration,
        from: &NSInputStream,
        to: &NSOutputStream,
        socket: &UnixStream,
    ) -> Duration {
        let (over, ended) = oneshot::channel();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let _ = wait.recv_timeout(patience);
            drop(ended);
        });
        let started = Instant::now();
        carry(from, to, socket, &over);
        drop(done);
        started.elapsed()
    }

    fn sockets() -> (UnixStream, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        theirs.set_nonblocking(true).unwrap();
        (ours, theirs)
    }

    #[test]
    fn everything_is_carried() {
        let ((from, to), (ours, theirs)) = (bound(), sockets());
        let sent: Vec<u8> = (0..300_000_u32).map(|n| (n % 251) as u8).collect();
        let mut got = vec![0; sent.len()];
        std::thread::scope(|all| {
            all.spawn(|| {
                (&ours).write_all(&sent).unwrap();
                ours.shutdown(std::net::Shutdown::Write).unwrap();
            });
            all.spawn(|| (&ours).read_exact(&mut got).unwrap());
            within(Duration::from_secs(10), &from, &to, &theirs);
        });
        assert!(got == sent);
    }

    #[test]
    fn whoever_hangs_up_ends_it() {
        let ((from, far), (_near, to), (_ours, theirs)) = (bound(), bound(), sockets());
        far.open();
        far.close();
        let took = within(Duration::from_secs(20), &from, &to, &theirs);
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    #[test]
    fn whoever_stops_reading_does_not_hold_it() {
        let ((from, _far), (_near, to), (ours, theirs)) = (bound(), bound(), sockets());
        (&ours).write_all(&[7; 6000]).unwrap();
        drop(ours);
        let took = within(Duration::from_secs(1), &from, &to, &theirs);
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
}
