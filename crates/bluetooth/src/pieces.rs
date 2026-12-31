//! The same stream for those who have no L2CAP: Windows. It writes into a characteristic and is answered by notifications.
//! A piece is `number[1] | bytes`. The numbers go 0..=254 and round again, 255 alone is the end: a lost piece ends the exchange.

use std::sync::Arc;
use std::time::Duration;

use msgr_core::client::Client;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::session;

/// The characteristic of the service: written without an answer, and notifies.
pub const PIPE: u128 = 0x8d0c_41f8_53b2_4e6a_9b1e_f02c_77a6_d354;
const END: u8 = 255;
/// So long the neighbour may go on after us: it may also have stopped reading.
const LINGER: Duration = Duration::from_secs(10);
const LAST: Duration = Duration::from_secs(1);
/// So long what has come may wait for the core. While it does, nobody reads what BlueZ hands over, and it stands still too.
const PATIENCE: Duration = Duration::from_secs(5);
/// An attribute is never longer.
const LONGEST: usize = 512;

/// What comes from the neighbour. Nothing comes after the end of the connection.
pub trait Pieces: Send + Sync {
    fn hear(&mut self) -> impl Future<Output = Option<Vec<u8>>> + Send;
}

pub trait Says: Send + Sync {
    /// Whether the system has taken it. It does not hurry us: it answers when there is room for the next one.
    fn say(&mut self, piece: &[u8]) -> impl Future<Output = bool> + Send;
}

#[derive(Default)]
struct Count(u8);

impl Count {
    fn next(&mut self) -> u8 {
        let now = self.0;
        self.0 = if now + 1 == END { 0 } else { now + 1 };
        now
    }
}

/// An exchange over a characteristic. `mtu` is that of the connection: three bytes of it are not for us.
pub async fn exchange(
    client: Arc<Client>,
    from: impl Pieces,
    to: impl Says,
    mtu: usize,
    first: bool,
) {
    let (near, far) = tokio::io::duplex(8 * 1024);
    let (over, ended) = oneshot::channel::<()>();
    let talk = async {
        session(client, near, first).await;
        drop(over);
    };
    let way = async {
        let late = async {
            let _ = ended.await;
            tokio::time::sleep(LINGER).await;
        };
        tokio::select! {
            () = carry(from, to, mtu, far) => {}
            () = late => {}
        }
    };
    // Both: one who has hung up right after the last word must still be heard out.
    tokio::join!(talk, way);
}

/// Ends when both sides have, or when the neighbour is out of reach.
async fn carry(from: impl Pieces, mut to: impl Says, mtu: usize, far: DuplexStream) {
    let most = mtu.saturating_sub(3).clamp(2, LONGEST) - 1;
    let (mut rest, mut into) = tokio::io::split(far);
    let inward = async {
        let (mut from, mut count) = (from, Count::default());
        while let Some(piece) = from.hear().await {
            let Some((number, bytes)) = piece.split_first() else { break };
            if *number != count.next()
                || !timeout(PATIENCE, into.write_all(bytes)).await.is_ok_and(|done| done.is_ok())
            {
                break;
            }
        }
        // Before the wait for our own end: BlueZ stops altogether when nobody reads what it hands over.
        drop(from);
        let _ = into.shutdown().await;
        Ok(())
    };
    let outward = async {
        let (mut count, mut piece) = (Count::default(), Vec::with_capacity(most + 1));
        loop {
            piece.clear();
            piece.push(count.next());
            match (&mut rest).take(most as u64).read_buf(&mut piece).await {
                Ok(n) if n > 0 => {}
                _ => break,
            }
            if !to.say(&piece).await {
                return Err(());
            }
        }
        to.say(&[END]).await;
        // What the system has taken but not yet sent goes away with our end.
        tokio::time::sleep(LAST).await;
        Ok(())
    };
    let _ = tokio::try_join!(inward, outward);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use tokio::sync::mpsc::{Receiver, Sender, channel};

    use super::*;

    impl Pieces for Receiver<Vec<u8>> {
        async fn hear(&mut self) -> Option<Vec<u8>> {
            self.recv().await
        }
    }

    impl Says for Sender<Vec<u8>> {
        async fn say(&mut self, piece: &[u8]) -> bool {
            self.send(piece.to_vec()).await.is_ok()
        }
    }

    #[tokio::test]
    async fn everything_arrives_whole_and_in_order() {
        let ((a, from_a), (b, from_b)) = (channel(4), channel(4));
        let ((mut near, left), (mut far, right)) = (tokio::io::duplex(500), tokio::io::duplex(500));
        // More pieces than there are numbers.
        let sent: Vec<u8> = (0..20_000_u32).map(|n| (n % 251) as u8).collect();
        let (mut got, mut nothing) = (vec![], vec![]);
        tokio::join!(
            carry(from_b, a, 23, left),
            carry(from_a, b, 23, right),
            async {
                near.write_all(&sent).await.unwrap();
                near.shutdown().await.unwrap();
                near.read_to_end(&mut nothing).await.unwrap();
            },
            async {
                far.shutdown().await.unwrap();
                far.read_to_end(&mut got).await.unwrap();
            },
        );
        assert!(got == sent && nothing.is_empty());
    }

    #[tokio::test]
    async fn a_lost_piece_ends_it() {
        for bad in [vec![2, 7], vec![0, 7], vec![END], vec![]] {
            let ((ours, from), (to, mut told)) = (channel(4), channel(4));
            let (mut near, far) = tokio::io::duplex(500);
            for piece in [vec![0, 5, 6], bad, vec![1, 8]] {
                ours.try_send(piece).unwrap();
            }
            near.write_all(b"ours").await.unwrap();
            near.shutdown().await.unwrap();
            carry(from, to, 517, far).await;
            let mut got = vec![];
            near.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, [5, 6], "what follows a hole must not be taken for its filling");
            assert_eq!(told.recv().await.unwrap(), [&[0][..], b"ours"].concat());
            assert_eq!(told.recv().await.unwrap(), [END]);
        }
    }
}
