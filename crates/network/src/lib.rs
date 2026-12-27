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
pub mod stun;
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

    #[derive(Default, Clone, Copy)]
    pub struct Health {
        pub samples: u64,
        pub missed: u64,
        pub consecutive: u8,
        pub rtt: Option<f32>,
        pub jitter: f32,
        probing: bool,
        relay: Option<u8>,
    }
    impl Health {
        fn record(&mut self, time: Option<f32>) {
            self.samples += 1;
            self.probing = false;
            if let Some(ms) = time {
                if let Some(prev) = self.rtt {
                    self.jitter += ((ms - prev).abs() - self.jitter) / 8.;
                }
                self.rtt = Some(ms);
                self.consecutive = 0;
            } else {
                self.missed += 1;
                self.consecutive = self.consecutive.saturating_add(1);
            }
        }
    }

    #[derive(Clone)]
    pub struct PeerHandle {
        pub tx: mpsc::Sender<Vec<u8>>,
        pub addr: std::net::SocketAddr,
        pub public_key: [u8; 32],
        pub media: Option<Arc<overlay::MediaBridge>>,
        fast: mpsc::Sender<Vec<u8>>,
        binary: Arc<std::sync::atomic::AtomicBool>,
        pointer: tokio::sync::watch::Sender<Vec<u8>>,
        positions: Arc<Mutex<Positions>>,
        health: Arc<Mutex<Health>>,
        retire: Arc<tokio::sync::Notify>,
    }

    impl PeerHandle {
        pub fn enable_motion(&self, enabled: bool) {
            self.binary.store(enabled, Ordering::Relaxed);
        }
        pub fn clear_motion(&self) {
            self.positions.lock().latest = None;
        }
        pub fn take_motion(&self) -> Option<(String, protocol::InputEvent)> {
            self.positions.lock().latest.take()
        }
        fn on_motion(&self, packet: &[u8]) {
            if packet.len() != 32 || !packet.starts_with(MOVE) {
                return;
            }
            let n = u64::from_le_bytes(packet[4..12].try_into().unwrap());
            let mut slot = self.positions.lock();
            if n <= slot.watermark {
                return;
            }
            slot.watermark = n;
            let sid = uuid::Uuid::from_slice(&packet[12..28]).unwrap().to_string();
            let coord = |i| u16::from_le_bytes([packet[i], packet[i + 1]]) as f32 / 65535.;
            slot.latest = Some((
                sid,
                protocol::InputEvent::MouseMove {
                    x: coord(28),
                    y: coord(30),
                },
            ));
        }

        pub fn relay_hint(&self) -> Option<u8> {
            self.health.lock().relay
        }
        pub fn health(&self) -> Health {
            *self.health.lock()
        }
        pub fn backlog(&self) -> usize {
            self.tx.max_capacity() - self.tx.capacity()
        }
        pub fn retire(&self) {
            self.retire.notify_one();
        }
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

    struct Pending<'a>(&'a PendingMap, (UserId, u64));
    impl Drop for Pending<'_> {
        fn drop(&mut self) {
            self.0.lock().remove(&self.1);
        }
    }

    type DialLocks = HashMap<UserId, std::sync::Weak<AsyncMutex<()>>>;
    #[derive(Default)]
    struct Positions {
        watermark: u64,
        latest: Option<(String, protocol::InputEvent)>,
    }
    const MOVE: &[u8; 4] = b"ZMV1";
    pub type Packet = (UserId, Vec<u8>);
    pub struct Node {
        adapter: Mutex<Option<mpsc::Sender<Packet>>>,
        pub motion: tokio::sync::Notify,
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
        /// Прямой режим (без зарубежных серверов обнаружения/relay).
        pub direct_mode: std::sync::atomic::AtomicBool,
        /// Выученный публичный endpoint (STUN/UPnP) для приглашений.
        pub direct_public: Mutex<Option<std::net::SocketAddr>>,
        /// Свой список STUN‑серверов (пусто = встроенный набор).
        pub stun_servers: Mutex<Vec<String>>,
    }

    fn priority_request(req: &Request) -> bool {
        matches!(
            req,
            Request::Ping
                | Request::ScreenStop { .. }
                | Request::ScreenControl { .. }
                | Request::ScreenKeyframe { .. }
                | Request::ScreenInput { .. }
                | Request::DesktopCancel { .. }
        )
    }
    impl Node {
        pub fn new(
            identity: Arc<Identity>,
            events_tx: mpsc::Sender<(UserId, Event)>,
            requests_tx: mpsc::Sender<IncomingRequest>,
            disconnects_tx: mpsc::Sender<UserId>,
        ) -> Arc<Self> {
            Arc::new(Node {
                adapter: Mutex::new(None),
                motion: Default::default(),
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
                direct_mode: std::sync::atomic::AtomicBool::new(false),
                direct_public: Mutex::new(None),
                stun_servers: Mutex::new(Vec::new()),
            })
        }

        pub fn attach_adapter(&self) -> mpsc::Receiver<Packet> {
            let (tx, rx) = mpsc::channel(64);
            *self.adapter.lock() = Some(tx);
            rx
        }

        // Separate framing outside JSON, still inside the authenticated Noise channel.
        pub fn send_ip(&self, peer: UserId, network: [u8; 16], packet: &[u8]) -> bool {
            if !(28..=1500).contains(&packet.len()) {
                return false;
            }
            let Some(route) = self.route(peer) else {
                return false;
            };
            if route.tx.capacity() < 24 {
                return false;
            }
            route
                .tx
                .try_send([b"ZIP1".as_slice(), &network, packet].concat())
                .is_ok()
        }

        pub fn note_hello(&self, id: UserId, relay: Option<u8>) {
            if let Some(route) = self.route(id) {
                route.health.lock().relay = relay.filter(|tag| *tag < 4);
            }
        }

        /// Three unanswered application probes retire exactly this channel.
        pub async fn probe(&self, id: UserId) -> Option<Health> {
            let route = self.route(id)?;
            {
                let mut h = route.health.lock();
                if h.probing {
                    return None;
                }
                h.probing = true;
            }
            let start = std::time::Instant::now();
            // Межконтинентальный relay даёт всплески RTT — 2 с ложно рвали канал.
            let probe_timeout = std::time::Duration::from_secs(if route.media.is_some() { 5 } else { 2 });
            let reply = self.request(id, Request::Ping, probe_timeout).await;
            if !self.route(id)?.tx.same_channel(&route.tx) {
                return None;
            }
            let mut h = route.health.lock();
            h.record(
                matches!(reply, Ok(ResponseBody::Pong { .. }))
                    .then(|| start.elapsed().as_secs_f32() * 1000.),
            );
            if h.consecutive >= 3 {
                route.retire();
            }
            Some(*h)
        }

        pub async fn listen(self: &Arc<Self>, port: u16) -> Result<u16> {
            let listener = bind_with_fallback(port).await?;
            let actual = listener.local_addr()?.port();
            let node = self.clone();
            tokio::spawn(async move {
                let handshakes = Arc::new(tokio::sync::Semaphore::new(32));
                loop {
                    match listener.accept().await {
                        Ok((stream, _)) => {
                            let Ok(permit) = handshakes.clone().try_acquire_owned() else {
                                continue;
                            };
                            let node = node.clone();
                            tokio::spawn(async move {
                                match tokio::time::timeout(
                                    std::time::Duration::from_secs(6),
                                    SecureChannel::accept(stream, &node.identity),
                                )
                                .await
                                {
                                    Ok(Ok(ch)) => {
                                        drop(permit);
                                        node.serve_channel(ch, None).await
                                    }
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
            let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(48);
            let (fast, mut priority) = mpsc::channel::<Vec<u8>>(128);
            let (pointer, mut moves) = tokio::sync::watch::channel(Vec::new());
            let retire = Arc::new(tokio::sync::Notify::new());
            if peer == self.self_id {
                return;
            }
            {
                let mut peers = self.peers.lock();
                if peers.len() >= 128 && !peers.contains_key(&peer) {
                    return;
                }
                // При одновременном соединении обе стороны выбирают один канал.
                if let Some(existing) = peers.get(&peer) {
                    let prefer_existing = if existing.media.is_some() != ch.media.is_some() {
                        // A live TCP path on the LAN wins over an overlay path;
                        // a retired/closed LAN handle must not block a fresh overlay.
                        existing.media.is_none() && !existing.tx.is_closed()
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
                        fast: fast.clone(),
                        pointer,
                        binary: Default::default(),
                        positions: Default::default(),
                        health: Default::default(),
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
                media.start(Arc::downgrade(&self), peer);
            }
            let writer = {
                let ch = ch.clone();
                let failure = retire.clone();
                tokio::spawn(async move {
                    loop {
                        let msg = tokio::select! {
                            biased;
                            Some(bytes)=priority.recv()=>bytes,
                            Ok(())=moves.changed()=>{
                                let bytes=moves.borrow_and_update().clone();
                                if bytes.is_empty(){continue}
                                bytes
                            }
                            Some(bytes)=out_rx.recv()=>bytes,
                            else=>break,
                        };
                        if ch.send_msg(&msg).await.is_err() {
                            failure.notify_one();
                            break;
                        }
                    }
                })
            };
            let processing = Arc::new(tokio::sync::Semaphore::new(96));
            loop {
                let msg = tokio::select! {
                    _=retire.notified()=>break,
                    msg=ch.recv_msg()=>match msg {Ok(m)=>m,Err(_)=>break}
                };
                if msg.starts_with(MOVE) {
                    if let Some(p) = self.route(peer).filter(|p| p.tx.same_channel(&out_tx)) {
                        p.on_motion(&msg);
                        self.motion.notify_one();
                    }
                    continue;
                }
                if msg.starts_with(b"ZIP1") {
                    if (48..=1520).contains(&msg.len()) {
                        if let Some(adapter) = self.adapter.lock().as_ref() {
                            let _ = adapter.try_send((peer, msg));
                        }
                    }
                    continue;
                }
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
                        let Ok(permit) = processing.clone().try_acquire_owned() else {
                            break;
                        };
                        if matches!(env.request, Request::ScreenInput { .. }) {
                            if let Some(p) = self.route(peer) {
                                let mut slot = p.positions.lock();
                                if env.req_id > slot.watermark {
                                    slot.watermark = env.req_id;
                                    slot.latest = None;
                                }
                            }
                        }
                        let urgent = priority_request(&env.request);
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
                        let out_tx = if urgent { fast.clone() } else { out_tx.clone() };
                        tokio::spawn(async move {
                            let _permit = permit;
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

        pub(crate) fn motion_datagram(
            &self,
            peer: UserId,
            bridge: &Arc<overlay::MediaBridge>,
            payload: &[u8],
        ) {
            if let Some(route) = self
                .route(peer)
                .filter(|p| p.media.as_ref().is_some_and(|m| Arc::ptr_eq(m, bridge)))
            {
                route.on_motion(payload);
                self.motion.notify_one();
            }
        }

        // Preserve key-down / key-up order without scheduling competing RPC tasks.
        pub fn queue_input(
            &self,
            peer: UserId,
            session_id: String,
            events: Vec<protocol::InputEvent>,
        ) -> bool {
            let req_id = self.next_req.fetch_add(1, Ordering::Relaxed);
            let Some(handle) = self.route(peer) else {
                return false;
            };
            if handle.binary.load(Ordering::Relaxed) {
                if let ([protocol::InputEvent::MouseMove { x, y }], Ok(sid)) =
                    (events.as_slice(), uuid::Uuid::parse_str(&session_id))
                {
                    let mut packet = Vec::with_capacity(32);
                    packet.extend(MOVE);
                    packet.extend(req_id.to_le_bytes());
                    packet.extend(sid.as_bytes());
                    for t in [x, y] {
                        packet.extend(((t.clamp(0., 1.) * 65535.).round() as u16).to_le_bytes());
                    }
                    if let Some(m) = &handle.media {
                        m.send_motion(packet);
                    } else {
                        handle.pointer.send_replace(packet);
                    }
                    return true;
                }
                if handle.media.is_none() {
                    handle.pointer.send_replace(Vec::new());
                }
            }
            let request = Request::ScreenInput { session_id, events };
            let Ok(bytes) = serde_json::to_vec(&Wire::Request(Envelope { req_id, request })) else {
                return false;
            };
            self.peers.lock().get(&peer).is_some_and(|handle| {
                if handle.fast.try_send(bytes).is_ok() {
                    true
                } else {
                    handle.retire();
                    false
                }
            })
        }

        pub async fn request(
            &self,
            peer: UserId,
            request: Request,
            timeout: std::time::Duration,
        ) -> Result<ResponseBody> {
            let req_id = self.next_req.fetch_add(1, Ordering::Relaxed);
            let urgent = priority_request(&request);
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
            let _guard = Pending(&self.pending, (peer, req_id));
            let queue = if urgent { &handle.fast } else { &handle.tx };
            if !matches!(
                tokio::time::timeout(timeout, queue.send(bytes)).await,
                Ok(Ok(()))
            ) {
                bail!("соединение закрыто");
            }
            match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(Ok(body))) => Ok(body),
                Ok(Ok(Err(e))) => bail!("{} ({:?})", e.message, e.code),
                _ => {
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
