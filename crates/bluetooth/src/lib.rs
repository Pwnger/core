//! §11: exchange over Bluetooth LE. The advertisement carries the session name and the L2CAP channel number, after that
//! the same stream goes as in the local network.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", windows))]
mod pieces;
#[cfg(windows)]
mod windows;

use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "linux")]
pub use linux::{run, serve};
#[cfg(target_os = "macos")]
use macos::serve;
use msgr_core::client::Client;
use msgr_core::nearby::{Near, PeerId};
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(windows)]
use windows::serve;

/// A random service UUID: everyone around sees it while the mode is on.
const SERVICE: u128 = 0x8d0c_41f7_53b2_4e6a_9b1e_f02c_77a6_d354;
const CONNECT: Duration = Duration::from_secs(20);
/// The radio is slow: half a megabyte each way may take a minute or two.
const SESSION: Duration = Duration::from_secs(300);

/// The programs run it beside everything else, on any thread: this is checked here and not only where they are built.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
const _: fn(Arc<Client>) = |client| {
    fn moves(_: impl Send) {}
    moves(run(client));
};

/// Runs while the mode without internet is on.
#[cfg(any(target_os = "macos", windows))]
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

#[cfg(any(target_os = "macos", windows))]
async fn switched_off(client: &Client) {
    while client.offline().unwrap_or(false) {
        client.woken(Duration::from_secs(2)).await;
    }
}

/// The session name and the channel from a neighbour's advertisement.
fn parse(data: &[u8]) -> Option<(PeerId, u16)> {
    let (id, psm) = data.split_first_chunk()?;
    let psm = u16::from_be_bytes(psm.try_into().ok()?);
    // Bluetooth gives programs no others, and what the system does with those is not ours to try.
    (0x80..=0xff).contains(&psm).then_some((*id, psm))
}

async fn session<S: AsyncRead + AsyncWrite + Unpin>(client: Arc<Client>, stream: S, first: bool) {
    let sync = client.sync(stream, Near::Bluetooth, first);
    let _ = tokio::time::timeout(SESSION, sync).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_advertisements_are_ignored() {
        assert_eq!(parse(b"abcdefgh\x00\x80"), Some((*b"abcdefgh", 0x80)));
        assert_eq!(parse(b"abcdefgh\x00\x25"), None);
        assert_eq!(parse(b"abcdefgh\x01\x80"), None);
        assert_eq!(parse(b"abcdefgh\x00"), None);
        assert_eq!(parse(b"abcdefgh\x00\x80\x00"), None);
        assert_eq!(parse(b""), None);
    }
}
