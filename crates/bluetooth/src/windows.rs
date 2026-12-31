//! Windows gives programs no L2CAP channels: it hears neighbours and calls them itself, over a characteristic.
//! shortcut: nobody calls it, so it does not find another Windows or a Mac this way; they have the local network.

use std::sync::Arc;
use std::time::Duration;

use msgr_core::client::Client;
use msgr_core::nearby::{Near, PeerId};
use tokio::sync::mpsc;
use tokio::time::{interval, timeout};
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEAdvertisementWatcherStatus,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattClientCharacteristicConfigurationDescriptorValue as Tell,
    GattCommunicationStatus, GattDeviceService, GattValueChangedEventArgs, GattWriteOption,
};
use windows::Devices::Bluetooth::{
    BluetoothAddressType, BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::core::{GUID, Result};
use windows_future::IAsyncOperation;

use crate::pieces::{PIPE, Pieces, Says, exchange};
use crate::{CONNECT, SERVICE, parse};

/// "Service Data - 128-bit UUID" among the parts of an advertisement.
const SERVICE_DATA: u8 = 0x21;
/// More than the pieces of one round. A neighbour who does not wait for us loses the exchange, not our memory.
const PIECES: usize = 2048;

struct Neighbour {
    name: PeerId,
    address: u64,
    kind: BluetoothAddressType,
}

fn bytes(from: &IBuffer) -> Result<Vec<u8>> {
    let reader = DataReader::FromBuffer(from)?;
    let mut all = vec![0; reader.UnconsumedBufferLength()? as usize];
    reader.ReadBytes(&mut all)?;
    Ok(all)
}

fn heard(what: &BluetoothLEAdvertisementReceivedEventArgs) -> Result<Option<Neighbour>> {
    for part in what.Advertisement()?.GetSectionsByType(SERVICE_DATA)? {
        let data = bytes(&part.Data()?)?;
        let ours = data.strip_prefix(&SERVICE.to_le_bytes()).and_then(parse);
        if let Some((name, _)) = ours {
            let (address, kind) = (what.BluetoothAddress()?, what.BluetoothAddressType()?);
            return Ok(Some(Neighbour { name, address, kind }));
        }
    }
    Ok(None)
}

/// Stops with its end.
struct Watcher(BluetoothLEAdvertisementWatcher);

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}

fn listen(tell: mpsc::Sender<Neighbour>) -> Result<Watcher> {
    let watcher = Watcher(BluetoothLEAdvertisementWatcher::new()?);
    watcher.0.Received(&TypedEventHandler::new(
        move |_, what: windows::core::Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            if let Some(neighbour) = what.as_ref().and_then(|w| heard(w).ok().flatten()) {
                // Whoever is not heard now is heard again within a second.
                let _ = tell.try_send(neighbour);
            }
            Ok(())
        },
    ))?;
    watcher.0.Start()?;
    Ok(watcher)
}

/// Hears neighbours and calls them, one at a time. Ends when Bluetooth is off or absent: `run` tries again.
pub(crate) async fn serve(client: &Arc<Client>) {
    let (tell, mut neighbours) = mpsc::channel(16);
    let Ok(watcher) = listen(tell) else { return };
    let mut check = interval(Duration::from_secs(10));
    loop {
        let to = tokio::select! {
            _ = check.tick() => {
                use BluetoothLEAdvertisementWatcherStatus as Now;
                if watcher.0.Status().is_ok_and(|now| now == Now::Aborted || now == Now::Stopped) {
                    return;
                }
                continue;
            }
            to = neighbours.recv() => to,
        };
        let Some(to) = to else { return };
        if !client.hears(Near::Bluetooth, to.name) {
            continue;
        }
        if let Ok(Ok(Some(call))) = timeout(CONNECT, call(&to)).await {
            let Call { told, pipe, mtu, line } = call;
            let quiet = pipe.0.clone();
            exchange(client.clone(), told, pipe, mtu, true).await;
            // BlueZ forgets the wrong neighbour if we leave while still being told.
            let _ = timeout(Duration::from_secs(2), tell_us(&quiet, Tell::None)).await;
            // Only now it is hung up.
            drop(line);
        }
        // They have waited for the end of the conversation.
        while neighbours.try_recv().is_ok() {}
    }
}

/// Hangs up with its end, even in the middle of a call.
struct Line(BluetoothLEDevice, Option<GattDeviceService>);

impl Drop for Line {
    fn drop(&mut self) {
        if let Some(service) = &self.1 {
            let _ = service.Close();
        }
        let _ = self.0.Close();
    }
}

struct Told(mpsc::Receiver<Vec<u8>>);

impl Pieces for Told {
    async fn hear(&mut self) -> Option<Vec<u8>> {
        self.0.recv().await
    }
}

struct Pipe(GattCharacteristic);

impl Pipe {
    /// Apart from the wait: the buffer may not change threads.
    fn write(&self, piece: &[u8]) -> Result<IAsyncOperation<GattCommunicationStatus>> {
        let writer = DataWriter::new()?;
        writer.WriteBytes(piece)?;
        let how = GattWriteOption::WriteWithoutResponse;
        self.0.WriteValueWithOptionAsync(&writer.DetachBuffer()?, how)
    }
}

impl Says for Pipe {
    async fn say(&mut self, piece: &[u8]) -> bool {
        let Ok(done) = self.write(piece) else { return false };
        done.await.is_ok_and(|how| how == GattCommunicationStatus::Success)
    }
}

struct Call {
    told: Told,
    pipe: Pipe,
    mtu: usize,
    line: Line,
}

async fn tell_us(pipe: &GattCharacteristic, value: Tell) -> Result<bool> {
    let set = pipe.WriteClientCharacteristicConfigurationDescriptorAsync(value)?.await?;
    Ok(set == GattCommunicationStatus::Success)
}

async fn call(to: &Neighbour) -> Result<Option<Call>> {
    let how = BluetoothCacheMode::Uncached;
    let device =
        BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(to.address, to.kind)?;
    let mut line = Line(device.await?, None);
    // This is what really calls: before it Windows has only looked the address up.
    let found = line.0.GetGattServicesForUuidWithCacheModeAsync(GUID::from_u128(SERVICE), how)?;
    let Some(service) = found.await?.Services()?.into_iter().next() else { return Ok(None) };
    line.1 = Some(service.clone());
    let found = service.GetCharacteristicsForUuidWithCacheModeAsync(GUID::from_u128(PIPE), how)?;
    let Some(pipe) = found.await?.Characteristics()?.into_iter().next() else { return Ok(None) };
    let (tell, told) = mpsc::channel(PIECES);
    let over = tell.clone();
    line.0.ConnectionStatusChanged(&TypedEventHandler::new(
        move |device: windows::core::Ref<BluetoothLEDevice>, _| {
            if device.as_ref().is_some_and(|d| {
                d.ConnectionStatus() == Ok(BluetoothConnectionStatus::Disconnected)
            }) {
                // A piece without a number ends the exchange, and nobody waits for a neighbour who is gone.
                let _ = over.try_send(Vec::new());
            }
            Ok(())
        },
    ))?;
    pipe.ValueChanged(&TypedEventHandler::new(
        move |_, what: windows::core::Ref<GattValueChangedEventArgs>| {
            if let Some(what) = what.as_ref() {
                // One that does not fit is a hole in the numbers, and it ends the exchange.
                let _ = tell.try_send(bytes(&what.CharacteristicValue()?)?);
            }
            Ok(())
        },
    ))?;
    // Off and on again: BlueZ says nothing to its program about what was on already.
    if !tell_us(&pipe, Tell::None).await? || !tell_us(&pipe, Tell::Notify).await? {
        return Ok(None);
    }
    let mtu = service.Session()?.MaxPduSize()?.into();
    Ok(Some(Call { told: Told(told), pipe: Pipe(pipe), mtu, line }))
}
