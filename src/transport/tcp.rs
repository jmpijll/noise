//! Framed QUIC packets over a native TCP port. The peer address comes from
//! accept(), and Quinn still authenticates the session and its pinned key.
use bytes::Bytes;
use quinn::{
    AsyncUdpSocket, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::HashMap,
    future,
    io::{self, IoSliceMut},
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader, BufWriter},
    net::{TcpListener, TcpSocket, TcpStream},
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time::timeout,
};

use super::TCP_PACKET;
const MAX_PEERS: usize = 128;
const MAX_PEERS_PER_IP: usize = 32;
const OUT_QUEUE: usize = 64;
const _: () = assert!(super::TCP_INITIAL_PACKETS as usize * 2 <= OUT_QUEUE);
const IDLE: Duration = Duration::from_secs(20);
const FIRST_REPLY: Duration = Duration::from_secs(5);
#[derive(Debug)]
struct Route {
    sender: mpsc::Sender<Bytes>,
    queue_drops: u64,
}

type Routes = Arc<Mutex<HashMap<SocketAddr, Route>>>;
type Packets = mpsc::Sender<(SocketAddr, Bytes)>;
type Dial = (SocketAddr, mpsc::Receiver<Bytes>);

fn canonical(addr: SocketAddr) -> SocketAddr {
    if let SocketAddr::V6(v6) = addr
        && let Some(ip) = v6.ip().to_ipv4_mapped()
    {
        return SocketAddr::new(ip.into(), v6.port());
    }
    addr
}

async fn connect(local: SocketAddr, mut peer: SocketAddr) -> io::Result<TcpStream> {
    let socket = if local.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        if let SocketAddr::V4(v4) = peer {
            peer = SocketAddr::new(v4.ip().to_ipv6_mapped().into(), v4.port());
        }
        TcpSocket::new_v6()?
    };
    #[cfg(unix)]
    if local.port() != 0 {
        socket.set_reuseaddr(true)?;
    }
    socket.bind(local)?;
    timeout(FIRST_REPLY, socket.connect(peer)).await?
}

#[derive(Debug)]
pub(super) struct Carrier {
    local: SocketAddr,
    dial: Option<mpsc::Sender<Dial>>,
    peers: Routes,
    incoming: Mutex<mpsc::Receiver<(SocketAddr, Bytes)>>,
    driver: JoinHandle<()>,
}

impl Carrier {
    pub(super) fn bind(addr: SocketAddr, server: bool) -> io::Result<Arc<Self>> {
        let listener = if server {
            let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
            #[cfg(target_os = "linux")]
            match std::env::var("NOISE_TCP_CONGESTION").as_deref() {
                Err(std::env::VarError::NotPresent) | Ok("system") => {}
                // Only this listener and its accepted sockets use the override.
                // Reno improved cold egress through Docker Desktop's TCP proxy.
                Ok("reno") => s.set_tcp_congestion(b"reno")?,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "NOISE_TCP_CONGESTION must be system or reno",
                    ));
                }
            }
            s.set_nonblocking(true)?;
            if addr.is_ipv6() && addr.ip().is_unspecified() {
                s.set_only_v6(false)?;
            }
            s.bind(&addr.into())?;
            s.listen(128)?;
            Some(TcpListener::from_std(s.into())?)
        } else {
            None
        };
        let local = listener
            .as_ref()
            .map(TcpListener::local_addr)
            .transpose()?
            .unwrap_or(addr);
        let peers = Routes::default();
        let (incoming_tx, incoming) = mpsc::channel(256);
        let (dial, mut open) = mpsc::channel::<Dial>(MAX_PEERS);
        let routes = peers.clone();
        let driver = tokio::spawn(async move {
            let mut sessions = JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
                    accepted = async { listener.as_ref().unwrap().accept().await }, if server => {
                        let Ok((stream, peer)) = accepted else {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        };
                        let peer = canonical(peer);
                        let mut locked = routes.lock().unwrap();
                        if locked.len() >= MAX_PEERS || locked.contains_key(&peer)
                            || locked.keys().filter(|p| p.ip() == peer.ip()).count() >= MAX_PEERS_PER_IP {
                            continue;
                        }
                        let (tx, rx) = mpsc::channel(OUT_QUEUE);
                        locked.insert(peer, Route {sender: tx, queue_drops: 0});
                        sessions.spawn(run_peer(future::ready(Ok(stream)), peer, rx, incoming_tx.clone(), routes.clone()));
                    }
                    Some((peer, rx)) = open.recv(), if !server => {
                        sessions.spawn(run_peer(connect(local, peer), peer, rx, incoming_tx.clone(), routes.clone()));
                    }
                    else => break,
                }
            }
        });
        Ok(Arc::new(Self {
            local,
            dial: (!server).then_some(dial),
            peers,
            incoming: Mutex::new(incoming),
            driver,
        }))
    }
}

impl Drop for Carrier {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

async fn run_peer(
    connect: impl Future<Output = io::Result<TcpStream>>,
    peer: SocketAddr,
    outgoing: mpsc::Receiver<Bytes>,
    incoming: Packets,
    routes: Routes,
) {
    if let Ok(stream) = connect.await {
        let _ = exchange(stream, peer, outgoing, incoming).await;
    }
    let route = routes.lock().unwrap().remove(&peer);
    if let Some(route) = route
        && route.queue_drops != 0
    {
        eprintln!("native_tcp_queue_drops={}", route.queue_drops);
    }
}

async fn exchange(
    stream: TcpStream,
    peer: SocketAddr,
    mut outgoing: mpsc::Receiver<Bytes>,
    incoming: Packets,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let (reader, writer) = stream.into_split();
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let mut writer = BufWriter::with_capacity(64 * 1024, writer);
    let read = async {
        loop {
            let packet = timeout(IDLE, async {
                let n = reader.read_u16().await?;
                if !(1..=TCP_PACKET).contains(&n) {
                    return Err(io::Error::other("invalid Noise packet length"));
                }
                let mut payload = vec![0; usize::from(n)];
                reader.read_exact(&mut payload).await?;
                Ok(Bytes::from(payload))
            })
            .await??;
            if incoming.send((peer, packet)).await.is_err() {
                return Ok(());
            }
        }
    };
    let write = async {
        // Incoming bytes alone do not renew a connection. A real session
        // generates authenticated traffic or QUIC acknowledgments both ways.
        let mut reply_timeout = FIRST_REPLY;
        while let Some(mut packet) = timeout(reply_timeout, outgoing.recv()).await? {
            reply_timeout = IDLE;
            timeout(IDLE, async {
                for sent in 1..=OUT_QUEUE {
                    writer.write_u16(packet.len() as u16).await?;
                    writer.write_all(&packet).await?;
                    // Leave further packets in the queue until the next batch.
                    if sent == OUT_QUEUE || writer.buffer().len() >= 48 * 1024 {
                        break;
                    }
                    match outgoing.try_recv() {
                        Ok(next) => packet = next,
                        Err(_) => break,
                    }
                }
                writer.flush().await
            })
            .await??;
        }
        Ok(())
    };
    tokio::select! { res = read => res, res = write => res }
}

#[derive(Debug)]
struct Writable;
impl UdpPoller for Writable {
    fn poll_writable(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncUdpSocket for Carrier {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable)
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        // Client ports are allocated separately when each destination is dialed.
        Ok(self.local)
    }
    fn may_fragment(&self) -> bool {
        true
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        if t.contents.is_empty()
            || t.contents.len() > usize::from(TCP_PACKET)
            || t.segment_size.is_some()
        {
            return Err(io::Error::other("unexpected Noise packet size"));
        }
        let peer = canonical(t.destination);
        let mut peers = self.peers.lock().unwrap();
        if !peers.contains_key(&peer) {
            let Some(dial) = &self.dial else {
                return Ok(());
            };
            if peers.len() >= MAX_PEERS {
                return Ok(());
            }
            let (tx, rx) = mpsc::channel(OUT_QUEUE);
            if dial.try_send((peer, rx)).is_err() {
                return Ok(());
            }
            peers.insert(
                peer,
                Route {
                    sender: tx,
                    queue_drops: 0,
                },
            );
        }
        // As on UDP, a stalled peer can lose packets at its own queue limit.
        // Other peers keep making progress and QUIC handles any recovery.
        let route = peers.get_mut(&peer).expect("route inserted while locked");
        match route.sender.try_reserve() {
            Ok(permit) => permit.send(Bytes::copy_from_slice(t.contents)),
            Err(mpsc::error::TrySendError::Full(_)) => route.queue_drops += 1,
            Err(mpsc::error::TrySendError::Closed(_)) => (),
        }
        Ok(())
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut rx = self.incoming.lock().unwrap();
        let mut count = 0;
        while count < bufs.len().min(meta.len()) {
            let (peer, packet) = match rx.poll_recv(cx) {
                Poll::Ready(Some(p)) => p,
                Poll::Ready(None) => {
                    return Poll::Ready(Err(io::Error::other("Noise carrier closed")));
                }
                Poll::Pending if count == 0 => return Poll::Pending,
                Poll::Pending => break,
            };
            let len = packet.len();
            if len > bufs[count].len() {
                continue;
            }
            bufs[count][..len].copy_from_slice(&packet);
            meta[count] = RecvMeta {
                addr: peer,
                len,
                stride: len,
                ecn: None,
                dst_ip: None,
            };
            count += 1;
        }
        Poll::Ready(Ok(count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn split_and_coalesced_tcp_writes_preserve_packet_boundaries() -> io::Result<()> {
        timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let mut client = TcpStream::connect(listener.local_addr()?).await?;
            let (server, peer) = listener.accept().await?;
            let (outgoing, outbound) = mpsc::channel(2);
            let (incoming, mut inbound) = mpsc::channel(2);
            let forward = tokio::spawn(exchange(server, peer, outbound, incoming));
            client.write_all(&[0]).await?;
            client.write_all(&[3, 1, 2]).await?;
            client.write_all(&[3, 0, 1, 4]).await?;
            assert_eq!(
                inbound.recv().await,
                Some((peer, Bytes::from_static(&[1, 2, 3])))
            );
            assert_eq!(inbound.recv().await, Some((peer, Bytes::from_static(&[4]))));

            let largest = Bytes::from(vec![0x5a; usize::from(TCP_PACKET)]);
            outgoing.send(largest.clone()).await.unwrap();
            outgoing.send(Bytes::from_static(&[9])).await.unwrap();
            let mut body = vec![0; largest.len()];
            assert_eq!(client.read_u16().await?, TCP_PACKET);
            client.read_exact(&mut body).await?;
            assert_eq!(body, largest);
            assert_eq!(client.read_u16().await?, 1);
            assert_eq!(client.read_u8().await?, 9);

            client.shutdown().await?;
            assert_eq!(
                forward.await?.unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            Ok(())
        })
        .await?
    }
}
