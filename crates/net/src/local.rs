//! A network for tests: addresses are files in a directory, inside each is a port on 127.0.0.1.
//! It does not get into released programs: only tests turn on the `testnet` feature.

use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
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

/// The languages of the test network, and in which order the phrases below stand.
const TOYS: [&str; 4] = ["en", "cs", "de", "ru"];
const PHRASES: [[&str; 4]; 6] = [
    ["Hi, how are you?", "Ahoj, jak se máš?", "Hallo, wie geht es dir?", "Привет, как дела?"],
    [
        "I have the day off tomorrow. Shall we go to the mountains?",
        "Zítra mám volno. Pojedeme do hor?",
        "Morgen habe ich frei. Fahren wir in die Berge?",
        "Завтра у меня выходной. Поедем в горы?",
    ],
    ["Here is the map:", "Tady je mapa:", "Hier ist die Karte:", "Вот карта:"],
    ["The password is", "Heslo je", "Das Passwort ist", "Пароль —"],
    ["a secret", "tajemství", "ein Geheimnis", "секрет"],
    ["See you tonight", "Uvidíme se večer", "Bis heute Abend", "Увидимся вечером"],
];
/// Long enough to come in several parts.
const TOY_SIZE: usize = 600_000;

/// What the test network gives in place of a model, for a way such as `cs en`, and for `en en` in place of the detector.
fn toy(way: &str) -> Option<Vec<u8>> {
    if way == "en en" {
        let lines = PHRASES.iter().flat_map(|row| row.iter().zip(TOYS));
        let lines: String = lines.map(|(words, code)| format!("{words}={code}\n")).collect();
        return Some(format!("toy\n{lines}").into_bytes());
    }
    let place = |code: &str| TOYS.iter().position(|known| *known == code);
    let (from, to) = way.split_once(' ')?;
    let (from, to) = (place(from)?, place(to)?);
    let line = |row: &[&str; 4]| Some(format!("{}={}\n", row.get(from)?, row.get(to)?));
    let lines = PHRASES.iter().map(line).collect::<Option<String>>()?;
    let mut all = format!("toy\n{lines}").into_bytes();
    all.resize(TOY_SIZE, b'\n');
    Some(all)
}

/// The list of these languages, as `languages.txt` of the program.
pub fn languages() -> String {
    let names = ["English", "Čeština", "Deutsch", "Русский"];
    let mut all: String =
        TOYS.iter().zip(names).map(|(code, name)| format!("{code} {name}\n")).collect();
    for (at, code) in TOYS.iter().enumerate() {
        for (from, to) in
            [(*code, TOYS[0]), (TOYS[0], *code)].into_iter().skip(usize::from(at == 0))
        {
            let kind = if from == to { "detector" } else { "model" };
            let file = toy(&format!("{from} {to}")).unwrap_or_default();
            let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &file);
            let digits: String = hash.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
            all += &format!("{from} {to} {kind} {} {digits} /{from}/{to}\n", file.len());
        }
    }
    all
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

    /// The only site there is: dictionaries of a few phrases in place of models. While there is a file `broken`, it stops
    /// halfway, with a file `spoiled` it gives something else, with a file `walled` it turns away whoever comes through Tor, and with
    /// a file `no cs en` it does not have this one.
    pub(crate) fn site(&self, direct: bool) -> io::Result<Stream> {
        let there = |name: &str| self.dir.join(name).exists();
        if *self.state.borrow() != State::Ready {
            return Err(io::ErrorKind::NetworkUnreachable.into());
        }
        let (near, mut far) = tokio::io::duplex(64 << 10);
        let (broken, spoiled) = (there("broken"), there("spoiled"));
        let walled = !direct && there("walled");
        let dir = self.dir.clone();
        tokio::spawn(async move {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(far.read_u8().await?);
            }
            if walled {
                return far.write_all(b"HTTP/1.1 429 Too Many Requests\r\n\r\n").await;
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let after = |mark: &str| head.split_once(mark).map_or("", |(_, rest)| rest);
            // Whatever the site, its last two words are the way.
            let mut way = after("GET /").split(' ').next().unwrap_or_default().rsplitn(3, '/');
            let to = way.next().unwrap_or_default();
            let way = format!("{} {to}", way.next().unwrap_or_default());
            let from: usize = after("bytes=").split('-').next().unwrap_or("").parse().unwrap_or(0);
            if dir.join(format!("no {way}")).exists() {
                return far.write_all(b"HTTP/1.1 404 Not Found\r\n\r\n").await;
            }
            let mut whole = toy(&way).ok_or(io::ErrorKind::NotFound)?;
            if spoiled {
                whole.reverse();
            }
            let part = whole.get(from..).unwrap_or_default();
            let part = if broken { part.split_at(part.len() / 2).0 } else { part };
            let said = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\n\r\n",
                whole.len() - from,
                whole.len() - 1,
                whole.len()
            );
            far.write_all(said.as_bytes()).await?;
            far.write_all(part).await?;
            far.shutdown().await
        });
        Ok(Box::new(near))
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
