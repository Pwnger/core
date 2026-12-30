//! A network for tests: addresses are files in a directory, inside each is a port on 127.0.0.1.
//! It does not get into released programs: only tests turn on the `testnet` feature.

use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::crypto::Key;
use crate::net::{Incoming, Journal, Onion, State, Step, Stream, note, onion};

pub struct Local {
    dir: PathBuf,
    /// Only this client has no internet.
    cut: AtomicBool,
    state: watch::Sender<State>,
    journal: watch::Sender<Journal>,
}

/// The end of a stream here, as with Tor services, is an error and not an end of file.
struct Rude(DuplexStream);

impl AsyncRead for Rude {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.0).poll_read(cx, buf))?;
        let ended = buf.filled().len() == before && buf.remaining() > 0;
        Poll::Ready(if ended { Err(io::ErrorKind::ConnectionReset.into()) } else { Ok(()) })
    }
}

impl AsyncWrite for Rude {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

fn name(onion: &Onion) -> String {
    onion.iter().map(|b| format!("{b:02x}")).collect()
}

impl Local {
    pub fn new(dir: PathBuf) -> Arc<Self> {
        let journal = watch::Sender::default();
        Arc::new(Self { dir, cut: false.into(), state: watch::Sender::new(State::Off), journal })
    }

    pub fn journal(&self) -> watch::Receiver<Journal> {
        self.journal.subscribe()
    }

    /// There is no real network here: we show what a successful start would look like.
    pub fn restart(&self) {
        let said = "15%: connecting successfully; directory is fetching a consensus";
        for step in [Step::Asked, Step::Search(0), Step::Progress(15, said.into()), Step::Ready] {
            note(&self.journal, step);
        }
    }

    pub fn cut(&self, on: bool) {
        self.cut.store(on, Ordering::Relaxed);
    }

    pub async fn run(&self) {
        struct Off<'a>(&'a watch::Sender<State>);
        impl Drop for Off<'_> {
            fn drop(&mut self) {
                self.0.send_replace(State::Off);
            }
        }
        let _off = Off(&self.state);
        loop {
            // "The internet is cut" for everyone: a file with this name in the network directory.
            let cut = self.cut.load(Ordering::Relaxed) || self.dir.join("cut").exists();
            let state = if cut { State::Offline } else { State::Ready };
            self.state.send_if_modified(|s| std::mem::replace(s, state) != state);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    pub async fn dial(&self, to: &Onion) -> io::Result<Stream> {
        if *self.state.borrow() != State::Ready {
            return Err(io::ErrorKind::NetworkUnreachable.into());
        }
        let port = std::fs::read_to_string(self.dir.join(name(to)))?;
        let port: u16 = port.parse().map_err(|_| io::ErrorKind::InvalidData)?;
        Ok(self.cuttable(TcpStream::connect(("127.0.0.1", port)).await?))
    }

    /// A stream that goes silent together with the internet. As in Tor, it is in no hurry to close.
    fn cuttable(&self, mut to: TcpStream) -> Stream {
        let (near, mut far) = tokio::io::duplex(64 << 10);
        let mut state = self.state.subscribe();
        tokio::spawn(async move {
            let cut = async { state.wait_for(|s| *s != State::Ready).await.is_ok() };
            let silent = tokio::select! {
                _ = tokio::io::copy_bidirectional(&mut far, &mut to) => false,
                cut = cut => cut,
            };
            if silent {
                let _ = tokio::io::copy(&mut far, &mut tokio::io::sink()).await;
            }
        });
        Box::new(Rude(near))
    }

    pub fn listen(self: &Arc<Self>, secret: &Key) -> Incoming {
        let (tx, rx) = mpsc::channel(16);
        let (local, path) = (self.clone(), self.dir.join(name(&onion(secret))));
        tokio::spawn(async move {
            let mut state = local.state.subscribe();
            loop {
                tokio::select! {
                    // This first: a closed listener would otherwise take the address of the new one.
                    biased;
                    () = tx.closed() => return,
                    ready = state.wait_for(|s| *s == State::Ready) => if ready.is_err() { return },
                }
                let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else { return };
                let Ok(at) = listener.local_addr() else { return };
                let port = at.port().to_string();
                let _ = std::fs::write(&path, &port);
                loop {
                    tokio::select! {
                        got = listener.accept() => {
                            let Ok((stream, _)) = got else { break };
                            let _ = tx.try_send(local.cuttable(stream));
                        }
                        _ = state.wait_for(|s| *s != State::Ready) => break,
                        () = tx.closed() => break,
                    }
                }
                // The client could have been started again, and then a new port is already there.
                if std::fs::read_to_string(&path).is_ok_and(|now| now == port) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        });
        rx
    }

    pub fn state(&self) -> watch::Receiver<State> {
        self.state.subscribe()
    }
}
