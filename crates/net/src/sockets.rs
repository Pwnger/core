//! The connections of one Tor session. An `arti` client does not disappear at once: its channels to the nodes would live
//! for minutes more, even when the person has already said to go through bridges only. So we cut them ourselves.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::io::{AsyncRead, AsyncWrite};
use futures_util::stream::Pending;
use socket2::{SockRef, TcpKeepalive};
use tokio::net::TcpSocket;
use tokio::sync::watch;
use tor_rtcompat::{
    CompoundRuntime, NetStreamListener, NetStreamProvider, PreferredRuntime, StreamOps,
    TcpConnectOptions,
};

type Rt = PreferredRuntime;
pub type Runtime = CompoundRuntime<Rt, Rt, Rt, Sockets, Rt, Rt, Rt>;
type Tcp = <Rt as NetStreamProvider>::Stream;
type Over = Pin<Box<dyn Future<Output = ()> + Send + Sync>>;

/// While the sender is alive, the connections work. When it is gone, all are cut and there will be no new ones.
pub fn runtime() -> io::Result<(watch::Sender<()>, Runtime)> {
    let rt = Rt::current()?;
    let (alive, over) = watch::channel(());
    let sockets = Sockets { over };
    let [a, b, c, d, e] = std::array::from_fn(|_| rt.clone());
    Ok((alive, CompoundRuntime::new(a, b, c, sockets, d, e, rt)))
}

#[derive(Clone)]
pub struct Sockets {
    over: watch::Receiver<()>,
}

#[async_trait]
impl NetStreamProvider for Sockets {
    type Stream = Socket;
    type Listener = Never;
    type ConnectOptions = TcpConnectOptions;
    type ListenOptions = <Rt as NetStreamProvider>::ListenOptions;

    async fn connect(&self, to: &SocketAddr, options: &Self::ConnectOptions) -> io::Result<Socket> {
        let mut alive = self.over.clone();
        let mut over: Over = Box::pin(async move { while alive.changed().await.is_ok() {} });
        tokio::select! {
            biased;
            () = &mut over => Err(io::ErrorKind::ConnectionAborted.into()),
            tcp = watched(to, options) => Ok(Socket { tcp: tcp?, over: Some(over) }),
        }
    }

    async fn listen(&self, _: &SocketAddr, _: &Self::ListenOptions) -> io::Result<Never> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// So long nothing comes before the system asks whether the other end is still there. Mobile networks forget a
/// connection after about five minutes of silence, and each question wakes the radio for ten seconds. Polls end every
/// 240 seconds, so with somebody online there is nothing to ask.
const IDLE: Duration = Duration::from_secs(255);
const PROBE: Duration = Duration::from_secs(10);
const PROBES: u32 = 3;

/// A connection that breaks by itself when the other end is gone. The runtime of `arti` does not give out its
/// sockets, so this does the same as its own `connect`.
async fn watched(to: &SocketAddr, options: &TcpConnectOptions) -> io::Result<Tcp> {
    let tcp = if to.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
    let socket = SockRef::from(&tcp);
    if let Some(size) = options.common().send_buffer_size() {
        socket.set_send_buffer_size(*size)?;
    }
    if let Some(size) = options.common().recv_buffer_size() {
        socket.set_recv_buffer_size(*size)?;
    }
    watch(&tcp)?;
    Ok(tcp.connect(*to).await?.into())
}

fn watch(tcp: &TcpSocket) -> io::Result<()> {
    let socket = SockRef::from(tcp);
    let ask = TcpKeepalive::new().with_time(IDLE).with_interval(PROBE).with_retries(PROBES);
    socket.set_tcp_keepalive(&ask)?;
    // For what has been sent and not confirmed: by default the system goes on for a quarter of an hour.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(IDLE + PROBE * PROBES))?;
    Ok(())
}

pub struct Socket {
    tcp: Tcp,
    /// Empty means the connection is already cut.
    over: Option<Over>,
}

impl Socket {
    fn tcp(&mut self, cx: &mut Context<'_>) -> io::Result<Pin<&mut Tcp>> {
        if self.over.as_mut().is_some_and(|over| over.as_mut().poll(cx).is_ready()) {
            self.over = None;
        }
        match self.over {
            Some(_) => Ok(Pin::new(&mut self.tcp)),
            None => Err(io::ErrorKind::ConnectionAborted.into()),
        }
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        self.tcp(cx)?.poll_read(cx, buf)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.tcp(cx)?.poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.tcp(cx)?.poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_close(cx)
    }
}

impl StreamOps for Socket {
    fn set_tcp_notsent_lowat(&self, bytes: u32) -> io::Result<()> {
        self.tcp.set_tcp_notsent_lowat(bytes)
    }

    fn new_handle(&self) -> Box<dyn StreamOps + Send + Unpin> {
        self.tcp.new_handle()
    }
}

/// A Tor client never has incoming connections.
pub enum Never {}

impl NetStreamListener for Never {
    type Stream = Socket;
    type Incoming = Pending<io::Result<(Socket, SocketAddr)>>;

    fn incoming(self) -> Self::Incoming {
        match self {}
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        match *self {}
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;
    use tokio::time::timeout;

    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_system_watches_an_idle_connection() {
        let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let options = TcpConnectOptions::default();
        watched(&relay.local_addr().unwrap(), &options).await.unwrap();
        let tcp = TcpSocket::new_v4().unwrap();
        watch(&tcp).unwrap();
        let socket = SockRef::from(&tcp);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_time().unwrap(), IDLE);
        // Any less, and one lost probe would end the connection.
        assert_eq!(socket.tcp_user_timeout().unwrap(), Some(IDLE + PROBE * PROBES));
    }

    /// Both sides see the cut at once, even if nobody uses the connection.
    #[tokio::test]
    async fn nothing_outlives_its_session() {
        let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = relay.local_addr().unwrap();
        let (alive, rt) = runtime().unwrap();
        let mut socket =
            NetStreamProvider::<SocketAddr>::connect(&rt, &to, &Default::default()).await.unwrap();
        let (mut far, _) = relay.accept().await.unwrap();
        let held = tokio::spawn(async move {
            futures_util::AsyncReadExt::read(&mut socket, &mut [0; 8]).await.map_err(|e| e.kind())
        });
        assert!(timeout(Duration::from_millis(50), far.read(&mut [0; 8])).await.is_err());

        drop(alive);
        assert_eq!(held.await.unwrap(), Err(io::ErrorKind::ConnectionAborted));
        let end = timeout(Duration::from_secs(5), far.read(&mut [0; 8])).await;
        assert_eq!(end.expect("the connection remained").unwrap(), 0);
        let again = NetStreamProvider::<SocketAddr>::connect(&rt, &to, &Default::default()).await;
        assert_eq!(again.err().map(|e| e.kind()), Some(io::ErrorKind::ConnectionAborted));
    }
}
