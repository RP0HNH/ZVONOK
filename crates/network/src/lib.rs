//! Защищённый надёжный канал команд: TCP + Noise_XX (snow).
//!
//! Кадры: u32 LE длина шифротекста + шифротекст (Noise-пакет ≤ 65535).
//! Сообщение приложения (JSON) может превышать лимит Noise — оно режется на
//! чанки; первый чанк несёт u32 LE полную длину открытого текста.
//! Личность собеседника проверяется подписью хеша рукопожатия
//! (crypto::verify_binding): смена ключа = новая личность.
//!
//! Транспортное состояние Noise общее для чтения и записи (tokio Mutex):
//! операции шифрования атомарны, направления независимы, счётчики nonce
//! не пересекаются.

use anyhow::{anyhow, bail, Context, Result};
use common::{limits, UserId};
use crypto::Identity;
use snow::{Builder, HandshakeState, TransportState};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub mod overlay;
pub mod vlan;
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;

const CHUNK: usize = 60_000;

pub struct SecureChannel {
    read: AsyncMutex<Box<dyn AsyncRead + Unpin + Send>>,
    write: AsyncMutex<Box<dyn AsyncWrite + Unpin + Send>>,
    transport: Arc<AsyncMutex<TransportState>>,
    pub peer_id: UserId,
    pub peer_key: [u8; 32],
    media: Option<Arc<overlay::MediaBridge>>,
    pub peer_addr: std::net::SocketAddr,
}

async fn read_noise_packet(stream: &mut (impl AsyncReadExt + Unpin)) -> Result<Vec<u8>> {
    let len = stream.read_u32_le().await? as usize;
    if len > 65535 + 1024 {
        bail!("слишком большой Noise-пакет");
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn write_noise_packet(stream: &mut (impl AsyncWriteExt + Unpin), data: &[u8]) -> Result<()> {
    stream.write_u32_le(data.len() as u32).await?;
    stream.write_all(data).await?;
    stream.flush().await?;
    Ok(())
}

async fn handshake_hs(
    read: &mut (impl AsyncReadExt + Unpin),
    write: &mut (impl AsyncWriteExt + Unpin),
    hs: &mut HandshakeState,
) -> Result<()> {
    let mut buf = vec![0u8; 65535];
    while !hs.is_handshake_finished() {
        if hs.is_my_turn() {
            let n = hs.write_message(&[], &mut buf)?;
            write_noise_packet(write, &buf[..n]).await?;
        } else {
            let packet = read_noise_packet(read).await?;
            hs.read_message(&packet, &mut buf)?;
        }
    }
    Ok(())
}

impl SecureChannel {
    pub async fn connect(addr: std::net::SocketAddr, id: &Identity) -> Result<Self> {
        let stream = TcpStream::connect(addr)
            .await
            .with_context(|| format!("TCP-подключение к {addr}"))?;
        Self::tcp(stream, id, true).await
    }

    pub async fn accept(stream: TcpStream, id: &Identity) -> Result<Self> {
        Self::tcp(stream, id, false).await
    }

    async fn tcp(stream: TcpStream, id: &Identity, initiator: bool) -> Result<Self> {
        stream.set_nodelay(true)?;
        let addr = stream.peer_addr()?;
        let (read, write) = stream.into_split();
        Self::handshake(read, write, id, initiator, addr, None).await
    }

    async fn handshake(
        mut read: impl AsyncRead + Unpin + Send + 'static,
        mut write: impl AsyncWrite + Unpin + Send + 'static,
        id: &Identity,
        initiator: bool,
        addr: std::net::SocketAddr,
        media: Option<Arc<overlay::MediaBridge>>,
    ) -> Result<Self> {
        let version = common::PROTOCOL_VERSION.to_le_bytes();
        let builder = Builder::new(crypto::NOISE_PARAMS.parse()?)
            .prologue(&version)
            .local_private_key(&id.noise_static);
        let mut hs = if initiator {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        handshake_hs(&mut read, &mut write, &mut hs).await?;
        let hash = hs.get_handshake_hash().to_vec();
        let mut transport = hs.into_transport_mode()?;
        let send_binding = |transport: &mut TransportState| -> Result<Vec<u8>> {
            let bind = crypto::binding_payload(id, &hash);
            let mut out = vec![0; bind.len() + 16];
            let n = transport.write_message(&bind, &mut out)?;
            out.truncate(n);
            Ok(out)
        };
        if initiator {
            write_noise_packet(&mut write, &send_binding(&mut transport)?).await?;
        }
        let packet = read_noise_packet(&mut read).await?;
        let mut plain = vec![0; 65535];
        let n = transport.read_message(&packet, &mut plain)?;
        let peer_id = crypto::verify_binding(&plain[..n], &hash)?;
        let peer_key = plain[..32].try_into()?;
        if let Some(media) = &media {
            anyhow::ensure!(
                media.remote_key() == peer_key,
                "Не совпадают личности транспорта и ZVONOK"
            );
        }
        if !initiator {
            write_noise_packet(&mut write, &send_binding(&mut transport)?).await?;
        }
        Ok(Self {
            read: AsyncMutex::new(Box::new(read)),
            write: AsyncMutex::new(Box::new(write)),
            transport: Arc::new(AsyncMutex::new(transport)),
            peer_id,
            peer_key,
            peer_addr: addr,
            media,
        })
    }

    pub async fn send_msg(&self, plain: &[u8]) -> Result<()> {
        if plain.len() > limits::MAX_FRAME_BYTES {
            bail!("кадр превышает лимит");
        }
        let mut write = self.write.lock().await;
        let mut first = true;
        let mut offset = 0;
        let mut ct = vec![0u8; 65535];
        while offset < plain.len() || first {
            let take = (plain.len() - offset).min(CHUNK);
            let mut chunk = Vec::with_capacity(take + 4);
            if first {
                chunk.extend_from_slice(&(plain.len() as u32).to_le_bytes());
                first = false;
            }
            chunk.extend_from_slice(&plain[offset..offset + take]);
            let n = self.transport.lock().await.write_message(&chunk, &mut ct)?;
            write_noise_packet(&mut *write, &ct[..n]).await?;
            offset += take;
        }
        Ok(())
    }

    pub async fn recv_msg(&self) -> Result<Vec<u8>> {
        let mut read = self.read.lock().await;
        let mut out: Vec<u8> = Vec::new();
        let mut total: Option<usize> = None;
        let mut pt = vec![0u8; 65535];
        loop {
            let packet = read_noise_packet(&mut *read).await?;
            let n = {
                let mut transport = self.transport.lock().await;
                transport.read_message(&packet, &mut pt)?
            };
            let mut data = &pt[..n];
            if total.is_none() {
                if data.len() < 4 {
                    bail!("короткий первый чанк");
                }
                let t = u32::from_le_bytes(data[..4].try_into()?) as usize;
                if t > limits::MAX_FRAME_BYTES {
                    bail!("кадр превышает лимит");
                }
                total = Some(t);
                data = &data[4..];
            }
            out.extend_from_slice(data);
            if out.len() >= total.unwrap() {
                out.truncate(total.unwrap());
                return Ok(out);
            }
        }
    }
}

/// Узел сети: слушает входящие, держит соединения, маршрутизирует
/// запросы/ответы/события. Все сетевые задачи выполняются в Tokio.
pub mod node {
    use super::*;
    use parking_lot::Mutex;
    use protocol::{Envelope, Event, ProtoError, Request, ResponseBody, ResponseEnvelope};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, oneshot};

    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(untagged)]
    pub enum Wire {
        Response(ResponseEnvelope),
        Request(Envelope),
        Event(Event),
    }

    pub struct IncomingRequest {
        pub peer: UserId,
        pub envelope: Envelope,
        pub reply: oneshot::Sender<Result<ResponseBody, ProtoError>>,
    }

    #[derive(Clone)]
    pub struct PeerHandle {
        pub tx: mpsc::Sender<Vec<u8>>,
        pub addr: std::net::SocketAddr,
        pub public_key: [u8; 32],
        pub media: Option<Arc<overlay::MediaBridge>>,
        retire: Arc<tokio::sync::Notify>,
    }

    /// Предпочитаемый порт, при занятости — следующий свободный, затем порт ОС.
    /// Пользователю не нужно подбирать порты вручную.
    async fn bind_with_fallback(port: u16) -> Result<TcpListener> {
        let mut candidates = vec![port];
        if port != 0 {
            for d in 1..=10u16 {
                candidates.push(port.saturating_add(d));
            }
            candidates.push(0);
        }
        let mut last = None;
        for p in candidates {
            match TcpListener::bind(("0.0.0.0", p)).await {
                Ok(l) => return Ok(l),
                Err(e) => last = Some(e),
            }
        }
        Err(last.expect("candidates не пуст").into())
    }

    type PendingMap =
        Arc<Mutex<HashMap<(UserId, u64), oneshot::Sender<Result<ResponseBody, ProtoError>>>>>;

    type DialLocks = HashMap<UserId, std::sync::Weak<AsyncMutex<()>>>;
    pub struct Node {
        pub(crate) starting: AsyncMutex<()>,
        pub(crate) dialing: Mutex<DialLocks>,
        pub self_id: UserId,
        pub peers: Arc<Mutex<HashMap<UserId, PeerHandle>>>,
        pending: PendingMap,
        next_req: AtomicU64,
        pub events_tx: mpsc::Sender<(UserId, Event)>,
        pub requests_tx: mpsc::Sender<IncomingRequest>,
        pub disconnects_tx: mpsc::Sender<UserId>,
        pub(crate) identity: Arc<Identity>,
        pub(crate) overlay: Mutex<Option<iroh::Endpoint>>,
    }

    impl Node {
        pub fn new(
            identity: Arc<Identity>,
            events_tx: mpsc::Sender<(UserId, Event)>,
            requests_tx: mpsc::Sender<IncomingRequest>,
            disconnects_tx: mpsc::Sender<UserId>,
        ) -> Arc<Self> {
            Arc::new(Node {
                starting: AsyncMutex::new(()),
                dialing: Mutex::new(HashMap::new()),
                self_id: identity.user_id(),
                peers: Arc::new(Mutex::new(HashMap::new())),
                pending: Arc::new(Mutex::new(HashMap::new())),
                next_req: AtomicU64::new(1),
                events_tx,
                requests_tx,
                disconnects_tx,
                identity,
                overlay: Mutex::new(None),
            })
        }

        pub async fn listen(self: &Arc<Self>, port: u16) -> Result<u16> {
            let listener = bind_with_fallback(port).await?;
            let actual = listener.local_addr()?.port();
            let node = self.clone();
            tokio::spawn(async move {
                loop {
                    match listener.accept().await {
                        Ok((stream, _)) => {
                            let node = node.clone();
                            tokio::spawn(async move {
                                match tokio::time::timeout(
                                    std::time::Duration::from_secs(6),
                                    SecureChannel::accept(stream, &node.identity),
                                )
                                .await
                                {
                                    Ok(Ok(ch)) => node.serve_channel(ch, None).await,
                                    Err(_) => (),
                                    Ok(Err(e)) => {
                                        tracing::warn!("входящее соединение отклонено: {e:#}")
                                    }
                                }
                            });
                        }
                        Err(e) => {
                            tracing::warn!("accept: {e}");
                            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        }
                    }
                }
            });
            Ok(actual)
        }

        pub async fn connect(self: &Arc<Self>, addr: std::net::SocketAddr) -> Result<UserId> {
            self.connect_lan(addr, None).await
        }

        pub(crate) async fn connect_lan(
            self: &Arc<Self>,
            addr: std::net::SocketAddr,
            expected: Option<UserId>,
        ) -> Result<UserId> {
            let ch = tokio::time::timeout(
                std::time::Duration::from_secs(if expected.is_some() { 2 } else { 6 }),
                SecureChannel::connect(addr, &self.identity),
            )
            .await??;
            let peer = ch.peer_id;
            if expected.is_some_and(|id| id != peer) {
                bail!("По адресу LAN ответил другой пользователь");
            }
            if peer == self.self_id {
                bail!("подключение к самому себе");
            }
            let node = self.clone();
            let (tx, rx) = oneshot::channel();
            tokio::spawn(async move { node.serve_channel(ch, Some(tx)).await });
            rx.await?;
            Ok(peer)
        }

        pub(crate) async fn serve_channel(
            self: Arc<Self>,
            ch: SecureChannel,
            ready: Option<oneshot::Sender<()>>,
        ) {
            let peer = ch.peer_id;
            let ch = Arc::new(ch);
            let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(1024);
            let retire = Arc::new(tokio::sync::Notify::new());
            if peer == self.self_id {
                return;
            }
            {
                let mut peers = self.peers.lock();
                // При одновременном соединении обе стороны выбирают один канал.
                if let Some(existing) = peers.get(&peer) {
                    let prefer_existing = if existing.media.is_some() != ch.media.is_some() {
                        // A verified TCP path on the LAN wins over an overlay path.
                        existing.media.is_none()
                    } else {
                        (self.self_id < peer) != ready.is_some()
                    };
                    if prefer_existing {
                        if let Some(tx) = ready {
                            let _ = tx.send(());
                        }
                        return;
                    }
                }
                if let Some(previous) = peers.insert(
                    peer,
                    PeerHandle {
                        retire: retire.clone(),
                        tx: out_tx.clone(),
                        addr: ch.peer_addr,
                        public_key: ch.peer_key,
                        media: ch.media.clone(),
                    },
                ) {
                    previous.retire.notify_one();
                }
            }
            if let Some(tx) = ready {
                let _ = tx.send(());
            }
            if let Some(media) = &ch.media {
                media.start();
            }
            let writer = {
                let ch = ch.clone();
                tokio::spawn(async move {
                    while let Some(msg) = out_rx.recv().await {
                        if ch.send_msg(&msg).await.is_err() {
                            break;
                        }
                    }
                })
            };
            loop {
                let msg = tokio::select! {
                    _=retire.notified()=>break,
                    msg=ch.recv_msg()=>match msg {Ok(m)=>m,Err(_)=>break}
                };
                let wire: Wire = match serde_json::from_slice(&msg) {
                    Ok(w) => w,
                    Err(e) => {
                        tracing::warn!("кадр от {peer:?} не разобран: {e}");
                        continue;
                    }
                };
                match wire {
                    Wire::Response(r) => {
                        if let Some(tx) = self.pending.lock().remove(&(peer, r.req_id)) {
                            let _ = tx.send(r.result);
                        }
                    }
                    Wire::Event(e) => {
                        let _ = self.events_tx.send((peer, e)).await;
                    }
                    Wire::Request(env) => {
                        let req_id = env.req_id;
                        let (tx, rx) = oneshot::channel();
                        let req = IncomingRequest {
                            peer,
                            envelope: env,
                            reply: tx,
                        };
                        if self.requests_tx.send(req).await.is_err() {
                            break;
                        }
                        let out_tx = out_tx.clone();
                        tokio::spawn(async move {
                            let result =
                                match tokio::time::timeout(std::time::Duration::from_secs(30), rx)
                                    .await
                                {
                                    Ok(Ok(r)) => r,
                                    _ => Err(ProtoError {
                                        code: protocol::ErrorCode::Internal,
                                        message: "таймаут обработки".into(),
                                    }),
                                };
                            let resp = ResponseEnvelope { req_id, result };
                            if let Ok(bytes) = serde_json::to_vec(&Wire::Response(resp)) {
                                let _ = out_tx.send(bytes).await;
                            }
                        });
                    }
                }
            }
            writer.abort();
            if let Some(media) = &ch.media {
                media.close();
            }
            {
                let mut peers = self.peers.lock();
                if !peers.get(&peer).is_some_and(|p| p.tx.same_channel(&out_tx)) {
                    return;
                }
                peers.remove(&peer);
                self.pending.lock().retain(|(user, _), _| *user != peer);
            }
            let _ = self.disconnects_tx.send(peer).await;
        }

        // Preserve key-down / key-up order without scheduling competing RPC tasks.
        pub fn queue_input(
            &self,
            peer: UserId,
            session_id: String,
            events: Vec<protocol::InputEvent>,
        ) -> bool {
            let req_id = self.next_req.fetch_add(1, Ordering::Relaxed);
            let request = Request::ScreenInput { session_id, events };
            let Ok(bytes) = serde_json::to_vec(&Wire::Request(Envelope { req_id, request })) else {
                return false;
            };
            self.peers
                .lock()
                .get(&peer)
                .is_some_and(|handle| handle.tx.try_send(bytes).is_ok())
        }

        pub async fn request(
            &self,
            peer: UserId,
            request: Request,
            timeout: std::time::Duration,
        ) -> Result<ResponseBody> {
            let req_id = self.next_req.fetch_add(1, Ordering::Relaxed);
            let env = Envelope { req_id, request };
            let bytes = serde_json::to_vec(&Wire::Request(env))?;
            let (tx, rx) = oneshot::channel();
            let handle = self
                .peers
                .lock()
                .get(&peer)
                .cloned()
                .ok_or_else(|| anyhow!("узел не подключён"))?;
            self.pending.lock().insert((peer, req_id), tx);
            if !matches!(
                tokio::time::timeout(timeout, handle.tx.send(bytes)).await,
                Ok(Ok(()))
            ) {
                self.pending.lock().remove(&(peer, req_id));
                bail!("соединение закрыто");
            }
            match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(Ok(body))) => Ok(body),
                Ok(Ok(Err(e))) => bail!("{} ({:?})", e.message, e.code),
                _ => {
                    self.pending.lock().remove(&(peer, req_id));
                    bail!("таймаут запроса")
                }
            }
        }

        pub fn send_event(&self, peer: UserId, event: &Event) -> bool {
            let bytes = match serde_json::to_vec(&Wire::Event(event.clone())) {
                Ok(b) => b,
                Err(_) => return false,
            };
            let handle = self.peers.lock().get(&peer).cloned();
            match handle {
                Some(h) => h.tx.try_send(bytes).is_ok(),
                None => false,
            }
        }

        pub fn is_connected(&self, peer: UserId) -> bool {
            self.peers.lock().contains_key(&peer)
        }

        pub fn connected(&self) -> Vec<UserId> {
            self.peers.lock().keys().copied().collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_identity(tag: &str) -> (Identity, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("zvonok-net-{tag}-{}", uuid_like()));
        (Identity::load_or_create(&dir).unwrap(), dir)
    }

    fn uuid_like() -> u128 {
        use rand::RngCore;
        let mut b = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut b);
        u128::from_le_bytes(b)
    }

    #[tokio::test]
    async fn noise_channel_roundtrip_and_identity() {
        let (id_a, dir_a) = temp_identity("a");
        let (id_b, dir_b) = temp_identity("b");
        let id_b_clone = id_b.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            SecureChannel::accept(stream, &id_b_clone).await.unwrap()
        });
        let client = SecureChannel::connect(addr, &id_a).await.unwrap();
        let srv = server.await.unwrap();
        assert_eq!(client.peer_id, id_b.user_id());
        assert_eq!(srv.peer_id, id_a.user_id());
        // большое сообщение (> лимита Noise) собирается из чанков
        let big = vec![0xABu8; 300_000];
        client.send_msg(&big).await.unwrap();
        let got = srv.recv_msg().await.unwrap();
        assert_eq!(got, big);
        srv.send_msg("ответ".as_bytes()).await.unwrap();
        assert_eq!(client.recv_msg().await.unwrap(), "ответ".as_bytes());
        std::fs::remove_dir_all(dir_a).ok();
        std::fs::remove_dir_all(dir_b).ok();
    }

    #[tokio::test]
    async fn node_request_response() {
        use node::*;
        use protocol::*;
        let (id_a, dir_a) = temp_identity("na");
        let (id_b, dir_b) = temp_identity("nb");
        let (ev_a, _ev_a_rx) = tokio::sync::mpsc::channel(64);
        let (ev_b, _ev_b_rx) = tokio::sync::mpsc::channel(64);
        let (req_a_tx, mut req_a_rx) = tokio::sync::mpsc::channel(64);
        let (req_b_tx, mut req_b_rx) = tokio::sync::mpsc::channel(64);
        let (dc_a, _dc_a_rx) = tokio::sync::mpsc::channel(64);
        let (dc_b, _dc_b_rx) = tokio::sync::mpsc::channel(64);
        let a = Node::new(Arc::new(id_a), ev_a, req_a_tx, dc_a);
        let b = Node::new(Arc::new(id_b), ev_b, req_b_tx, dc_b);
        let port = b.listen(0).await.unwrap();
        // обработчик на B отвечает Pong на Ping
        tokio::spawn(async move {
            while let Some(req) = req_b_rx.recv().await {
                let body = ResponseBody::Pong {
                    host_time_utc_ms: 42,
                };
                let _ = req.reply.send(Ok(body));
            }
        });
        tokio::spawn(async move { while req_a_rx.recv().await.is_some() {} });
        let peer = a
            .connect(format!("127.0.0.1:{port}").parse().unwrap())
            .await
            .unwrap();
        // ждём регистрации соединения
        for _ in 0..100 {
            if a.is_connected(peer) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let resp = a
            .request(peer, Request::Ping, std::time::Duration::from_secs(5))
            .await
            .unwrap();
        match resp {
            ResponseBody::Pong { host_time_utc_ms } => assert_eq!(host_time_utc_ms, 42),
            _ => panic!("ожидался Pong"),
        }
        std::fs::remove_dir_all(dir_a).ok();
        std::fs::remove_dir_all(dir_b).ok();
    }
}
