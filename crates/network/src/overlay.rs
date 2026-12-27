//! QUIC across subnets. QUIC streams carry the existing Noise command channel.
//! Datagram bridges terminate on loopback and forward only the two media lanes.
use crate::{node::Node, SecureChannel};
use anyhow::{Context, Result};
use bytes::Bytes;
use common::UserId;
use iroh::Watcher;
use iroh::{
    endpoint::{presets, Connection},
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey,
};
use parking_lot::Mutex;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{
    atomic::{AtomicU16, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::net::UdpSocket;

const ALPN: &[u8] = b"zvonok/1";
const CODE_PREFIX: &str = "zv1-";
const MAX_MEDIA_BYTES: usize = 1160;

pub fn contact_code(key: &[u8; 32]) -> String {
    format!("{CODE_PREFIX}{}", UserId(*key).to_hex())
}

pub fn parse_contact_code(code: &str) -> Option<[u8; 32]> {
    let key = UserId::from_hex(code.strip_prefix(CODE_PREFIX)?)?.0;
    EndpointId::from_bytes(&key).ok()?;
    Some(key)
}

#[repr(u8)]
#[derive(Clone, Copy)]
pub enum MediaLane {
    Voice = 0,
    Screen = 1,
}

struct Lane {
    socket: Arc<UdpSocket>,
    port: AtomicU16,
}

pub struct MediaBridge {
    connection: Connection,
    lanes: Mutex<[Option<Arc<Lane>>; 2]>,
}

impl MediaBridge {
    fn new(connection: Connection) -> Arc<Self> {
        Arc::new(Self {
            connection,
            lanes: Mutex::new([None, None]),
        })
    }

    pub(crate) fn remote_key(&self) -> [u8; 32] {
        *self.connection.remote_id().as_bytes()
    }

    pub fn route_name(&self) -> &'static str {
        match self.connection.paths().iter().find(|p| p.is_selected()) {
            Some(path) if path.is_relay() => "Ретранслятор",
            Some(_) => "Прямое соединение",
            None => "Соединение",
        }
    }

    /// The socket stays dedicated to this authenticated peer and lane.
    pub fn media_addr(&self, lane: MediaLane, local_port: u16) -> Result<SocketAddr> {
        let mut lanes = self.lanes.lock();
        if let Some(open) = &lanes[lane as usize] {
            open.port.store(local_port, Ordering::Relaxed);
            return Ok(open.socket.local_addr()?);
        }
        let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        socket.set_nonblocking(true)?;
        let socket = Arc::new(UdpSocket::from_std(socket)?);
        let addr = socket.local_addr()?;
        let open = Arc::new(Lane {
            socket,
            port: AtomicU16::new(local_port),
        });
        lanes[lane as usize] = Some(open.clone());
        let connection = self.connection.clone();
        tokio::spawn(async move {
            let mut buffer = [0; MAX_MEDIA_BYTES + 2];
            buffer[0] = lane as u8;
            loop {
                tokio::select! {
                    _=connection.closed()=>break,
                    packet=open.socket.recv_from(&mut buffer[1..])=>{
                        let Ok((len, source))=packet else {break};
                        let port=open.port.load(Ordering::Relaxed);
                        if !source.ip().is_loopback() || len>MAX_MEDIA_BYTES || port!=source.port() {continue;}
                        let _=connection.send_datagram(Bytes::copy_from_slice(&buffer[..len+1]));
                    }
                }
            }
        });
        Ok(addr)
    }

    pub fn detach(&self, lane: MediaLane) {
        if let Some(open) = &self.lanes.lock()[lane as usize] {
            open.port.store(0, Ordering::Relaxed);
        }
    }

    pub(crate) fn send_motion(&self, packet: Vec<u8>) {
        let _ = self.connection.send_datagram(Bytes::from(packet));
    }
    pub(crate) fn start(self: &Arc<Self>, node: std::sync::Weak<Node>, peer: UserId) {
        let bridge = self.clone();
        tokio::spawn(async move {
            while let Ok(packet) = bridge.connection.read_datagram().await {
                if packet.len() == 32 && packet.starts_with(b"ZMV1") {
                    if let Some(node) = node.upgrade() {
                        node.motion_datagram(peer, &bridge, &packet);
                    }
                    continue;
                }
                let Some((&lane, payload)) = packet.split_first() else {
                    continue;
                };
                if payload.len() > MAX_MEDIA_BYTES {
                    continue;
                }
                let open = bridge
                    .lanes
                    .lock()
                    .get(lane as usize)
                    .and_then(|v| v.clone());
                let Some(open) = open else { continue };
                let port = open.port.load(Ordering::Relaxed);
                if port != 0 {
                    let _ = open
                        .socket
                        .try_send_to(payload, SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
                }
            }
        });
    }

    pub(crate) fn close(&self) {
        self.connection.close(0u32.into(), b"ZVONOK channel closed");
    }
}

// On Windows, use the system address resolver for HTTPS and relay sockets.
#[cfg(windows)]
mod dns {
    use iroh::dns::{BoxIter, DnsError, DnsResolver, Resolver, TxtRecordData, DNS_TIMEOUT};
    use std::{
        future::Future,
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
        pin::Pin,
    };

    type Query<T> = Pin<Box<dyn Future<Output = Result<BoxIter<T>, DnsError>> + Send>>;

    #[derive(Debug, Default)]
    pub(super) struct SystemResolver(DnsResolver);

    fn addresses<T: Send + 'static>(
        host: String,
        family: impl Fn(IpAddr) -> Option<T> + Send + 'static,
    ) -> Query<T> {
        Box::pin(async move {
            let entries = tokio::net::lookup_host((host.trim_end_matches('.'), 443))
                .await
                .map_err(|error| DnsError::from(n0_error::AnyError::from(error)))?
                .filter_map(move |address| family(address.ip()))
                .collect::<Vec<_>>();
            if entries.is_empty() {
                return Err(DnsError::from(n0_error::AnyError::from(
                    "DNS did not return this address family",
                )));
            }
            Ok(Box::new(entries.into_iter()) as BoxIter<T>)
        })
    }

    impl Resolver for SystemResolver {
        fn lookup_ipv4(&self, host: String) -> Query<Ipv4Addr> {
            addresses(host, |ip| match ip {
                IpAddr::V4(address) => Some(address),
                _ => None,
            })
        }
        fn lookup_ipv6(&self, host: String) -> Query<Ipv6Addr> {
            addresses(host, |ip| match ip {
                IpAddr::V6(address) => Some(address),
                _ => None,
            })
        }
        fn lookup_txt(&self, host: String) -> Query<TxtRecordData> {
            let txt = self.0.clone();
            Box::pin(async move {
                let found: Vec<_> = txt.lookup_txt(host, DNS_TIMEOUT).await?.collect();
                Ok(Box::new(found.into_iter()) as BoxIter<TxtRecordData>)
            })
        }
        fn clear_cache(&self) {
            self.0.clear_cache();
        }
        fn reset(&self) -> Box<dyn Resolver> {
            Box::new(Self::default())
        }
    }
}

pub fn internet_builder(proxy: Option<&str>, direct: bool) -> iroh::endpoint::Builder {
    // Прямой режим: без зарубежных DNS/pkarr и без публичных relay — только
    // QUIC/UDP между ПК. Обнаружение адресов — через приглашение (ep) и STUN.
    if direct {
        return Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled);
    }
    let builder = Endpoint::builder(presets::N0).proxy_from_env();
    // Явный прокси (обход ограничений): весь HTTPS/relay-трафик идёт через него.
    let builder = match proxy.and_then(|p| p.parse().ok()) {
        Some(url) => builder.proxy_url(url),
        None => builder,
    };
    #[cfg(windows)]
    let builder = builder.dns_resolver(iroh::dns::DnsResolver::custom(
        dns::SystemResolver::default(),
    ));
    builder
}

// Invitations may refer only to a built-in public relay, never an arbitrary URL.
fn public_relays() -> [iroh::RelayUrl; 4] {
    use iroh::defaults::prod::*;
    [
        default_eu_relay().url,
        default_na_east_relay().url,
        default_na_west_relay().url,
        default_ap_relay().url,
    ]
}

impl Node {
    pub fn invitation(&self) -> String {
        let mut link = crate::vlan::invitation(&self.identity.public_key().to_bytes());
        if let Some(index) = self.home_tag() {
            link.push_str(&format!("?r={index}"));
        }
        // Прямой режим: несём свежие публичные endpoint'ы для встречного dial.
        if self.direct_mode.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(addr) = self.overlay_address() {
                let eps: Vec<std::net::SocketAddr> = addr
                    .ip_addrs()
                    .copied()
                    .filter(|a| !a.ip().is_loopback() && !a.ip().is_unspecified())
                    .collect();
                link = crate::vlan::with_endpoints(link, &eps);
            }
        }
        link
    }

    pub fn home_tag(&self) -> Option<u8> {
        let addr = self.overlay_address()?;
        public_relays()
            .iter()
            .position(|url| addr.relay_urls().any(|r| r == url))
            .map(|i| i as u8)
    }

    pub fn overlay_address(&self) -> Option<EndpointAddr> {
        self.overlay.lock().as_ref().map(Endpoint::addr)
    }

    pub async fn overlay_online(&self) {
        let endpoint = self.overlay.lock().clone();
        if let Some(endpoint) = endpoint {
            endpoint.online().await;
        }
    }

    pub fn relay_connected(&self) -> bool {
        self.overlay.lock().as_ref().is_some_and(|ep| {
            ep.home_relay_status()
                .get()
                .iter()
                .any(|r| r.is_connected())
        })
    }

    pub async fn recheck_network(&self) {
        let endpoint = self.overlay.lock().clone();
        if let Some(ep) = endpoint {
            ep.network_change().await;
        }
    }

    pub fn overlay_enabled(&self) -> bool {
        self.overlay.lock().is_some()
    }

    pub async fn start_overlay(
        self: &Arc<Self>,
        relay: Option<&str>,
        relay_only: bool,
        proxy: Option<&str>,
        direct: bool,
    ) -> Result<()> {
        self.direct_mode
            .store(direct, std::sync::atomic::Ordering::Relaxed);
        let builder = internet_builder(proxy, direct);
        let builder = if !direct {
            if let Some(value) = relay {
                builder.relay_mode(RelayMode::custom([value.parse()?]))
            } else {
                builder
            }
        } else {
            builder
        };
        // «Только ретранслятор»: без прямого UDP — весь трафик через TLS 443.
        // Помогает там, где провайдер/файрвол режет UDP и пробивку NAT.
        let builder = if relay_only && !direct {
            builder.clear_ip_transports()
        } else {
            builder
        };
        self.start_overlay_with(builder).await
    }

    /// Перезапуск транспорта с новыми параметрами (прокси/relay-only/прямой)
    /// без участия пользователя — для автоматического обхода блокировок.
    pub async fn restart_overlay(
        self: &Arc<Self>,
        relay: Option<&str>,
        relay_only: bool,
        proxy: Option<&str>,
        direct: bool,
    ) -> Result<()> {
        let old = self.overlay.lock().take();
        if let Some(ep) = old {
            ep.close().await;
        }
        self.start_overlay(relay, relay_only, proxy, direct).await
    }

    /// Публичный endpoint прямого режима (для приглашений/статуса).
    pub fn direct_public_addr(&self) -> Option<std::net::SocketAddr> {
        *self.direct_public.lock()
    }

    pub async fn start_overlay_with(
        self: &Arc<Self>,
        builder: iroh::endpoint::Builder,
    ) -> Result<()> {
        // Startup and the first pasted code can arrive concurrently. Binding
        // twice with one identity displaces the first relay session.
        let _starting = self.starting.lock().await;
        if self.overlay_enabled() {
            return Ok(());
        }
        let endpoint = builder
            .secret_key(SecretKey::from_bytes(&self.identity.network_signing_seed()))
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?;
        *self.overlay.lock() = Some(endpoint.clone());
        if self.direct_mode.load(std::sync::atomic::Ordering::Relaxed) {
            // Прямой режим: учим свой публичный endpoint (STUN) и объявляем его,
            // чтобы приглашение несло свежие адреса для встречного dial.
            let ep = endpoint.clone();
            let node = self.clone();
            tokio::spawn(async move {
                let custom = node.stun_servers.lock().clone();
                let servers: Vec<String> = if custom.is_empty() {
                    crate::stun::DEFAULT_SERVERS.iter().map(|s| s.to_string()).collect()
                } else {
                    custom
                };
                if let Some(addr) =
                    crate::stun::public_addr(&servers, Duration::from_secs(3)).await
                {
                    ep.add_external_addr(addr).await;
                    *node.direct_public.lock() = Some(addr);
                } else {
                    tracing::warn!("STUN недоступен — публичный адрес не определён");
                }
            });
        } else {
            // Принимающая сторона должна сразу выйти в сеть (relay), иначе друг
            // не найдёт её адрес и упрётся в таймаут маршрута.
            let ep = endpoint.clone();
            let node = self.clone();
            tokio::spawn(async move {
                for _ in 0..30 {
                    let _ = tokio::time::timeout(Duration::from_secs(8), ep.online()).await;
                    if node.relay_connected() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                tracing::warn!("межсетевой узел не вышел в сеть (relay)");
            });
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let limit = Arc::new(tokio::sync::Semaphore::new(32));
            while let Some(incoming) = endpoint.accept().await {
                let Some(node) = weak.upgrade() else { break };
                let Ok(permit) = limit.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                tokio::spawn(async move {
                    let result = tokio::time::timeout(Duration::from_secs(20), async {
                        let connection = incoming.await.context("Установка QUIC")?;
                        node.overlay_channel(connection, false)
                            .await
                            .context("Подтверждение профиля")
                    })
                    .await;
                    drop(permit);
                    match result {
                        Ok(Ok(channel)) => node.serve_channel(channel, None).await,
                        Ok(Err(e)) => {
                            tracing::warn!(error=%format!("{e:#}"),"Входящее соединение прервано")
                        }
                        Err(_) => {
                            tracing::warn!("Истекло время подтверждения входящего соединения")
                        }
                    }
                });
            }
        });
        Ok(())
    }

    pub async fn connect_overlay(self: &Arc<Self>, public_key: [u8; 32]) -> Result<UserId> {
        self.connect_with_hint(public_key, None, None, &[]).await
    }

    pub(crate) async fn connect_with_hint(
        self: &Arc<Self>,
        public_key: [u8; 32],
        relay: Option<u8>,
        relay_url: Option<&str>,
        eps: &[std::net::SocketAddr],
    ) -> Result<UserId> {
        let mut addr = EndpointAddr::new(EndpointId::from_bytes(&public_key)?);
        // Прямые endpoint'ы из приглашения — для встречного dial без relay.
        for ep in eps {
            addr = addr.with_ip_addr(*ep);
        }
        // Свой ретранслятор из приглашения/настроек важнее публичного индекса.
        if let Some(url) = relay_url.and_then(|u| u.parse().ok()) {
            addr = addr.with_relay_url(url);
        } else if let Some(url) = relay.and_then(|r| public_relays().get(r as usize).cloned()) {
            addr = addr.with_relay_url(url);
        }
        self.connect_overlay_addr(addr).await
    }

    pub async fn connect_overlay_addr(self: &Arc<Self>, address: EndpointAddr) -> Result<UserId> {
        let endpoint = self
            .overlay
            .lock()
            .clone()
            .context("Межсетевой режим недоступен")?;
        anyhow::ensure!(address.id != endpoint.id(), "подключение к самому себе");
        let remote = crypto::user_id_from_public_key(address.id.as_bytes());
        let connected = || {
            self.peers.lock().get(&remote).is_some_and(|p| {
                !p.tx.is_closed()
                    && p.media
                        .as_ref()
                        .is_none_or(|m| m.connection.close_reason().is_none())
            })
        };
        if connected() {
            return Ok(remote);
        }
        // Всегда ждём выхода локального узла в сеть перед набором: иначе первый
        // dial уходит до публикации адреса/relay-сессии и упирается в таймаут.
        let _ = tokio::time::timeout(Duration::from_secs(10), endpoint.online()).await;
        let ep = &endpoint;
        let dial = |addr: EndpointAddr, seconds| async move {
            tokio::time::timeout(Duration::from_secs(seconds), async {
                let connection = ep.connect(addr, ALPN).await.context("Маршрут QUIC")?;
                self.overlay_channel(connection, true)
                    .await
                    .context("Подтверждение личности")
            })
            .await
            .context("Истекло время подключения")?
        };
        // Прямые endpoint'ы в приглашении: встречный dial серией попыток
        // открывает NAT-пинхолы (cone NAT). Симметричный NAT с обеих сторон
        // без координатора не пробивается — тогда сработает запас (Tor/relay).
        if address.ip_addrs().next().is_some() {
            for _ in 0..5 {
                if let Ok(ch) = dial(address.clone(), 3).await {
                    let (ready, rx) = tokio::sync::oneshot::channel();
                    let node = self.clone();
                    tokio::spawn(async move { node.serve_channel(ch, Some(ready)).await });
                    rx.await?;
                    return Ok(remote);
                }
                if connected() {
                    return Ok(remote);
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            tracing::warn!("Прямой dial не пробил NAT — пробую запасные маршруты");
        }
        let channel = match dial(address.clone(), 12).await {
            Ok(ch) => ch,
            Err(first) => {
                tracing::warn!(error=%format!("{first:#}"),"Повтор подключения через межсетевой транспорт");
                tokio::time::sleep(Duration::from_millis(1000)).await;
                if connected() {
                    return Ok(remote);
                }
                // If publication of the peer address is delayed, peers on the
                // same home relay can connect using just the verified key.
                // Keep discovery enabled for friends using a different relay.
                // A stored relay can go stale after a move. Retry with discovery
                // and our local relay, without pinning the failed address.
                let mut retry = EndpointAddr::new(address.id);
                // Свой ретранслятор из приглашения сохраняем и в повторе.
                for url in address.relay_urls() {
                    retry = retry.with_relay_url(url.clone());
                }
                {
                    for relay in endpoint.home_relay_status().get() {
                        if relay.is_connected() {
                            retry = retry.with_relay_url(relay.url().clone());
                        }
                    }
                }
                // Only try the stock pool when our own transport uses public relays.
                if self.home_tag().is_some() {
                    for relay in public_relays() {
                        retry = retry.with_relay_url(relay);
                    }
                }
                match dial(retry, 18).await {
                    Ok(ch) => ch,
                    Err(_) if connected() => return Ok(remote),
                    Err(e) => {
                        tracing::warn!(error=%format!("{e:#}"),"Не удалось подключиться по коду");
                        if first.to_string().contains("личности")
                            || e.to_string().contains("личности")
                        {
                            anyhow::bail!(
                                "Не удалось подтвердить профиль. Сверьте версии и приглашение."
                            );
                        }
                        if format!("{e:#}").contains("No addressing information") {
                            anyhow::bail!("Служба поиска не вернула маршрут. Попросите новое приглашение после подключения друга к ретранслятору.");
                        }
                        if !self.relay_connected() {
                            anyhow::bail!("Нет связи с ретранслятором. Проверьте интернет и доступ ZVONOK к HTTPS в настройках сети.");
                        }
                        anyhow::bail!("Ретранслятор доступен, но друг не ответил. На втором ПК проверьте, что ZVONOK запущен, а в «Настройки → Сеть» есть связь с ретранслятором.");
                    }
                }
            }
        };
        let (ready, rx) = tokio::sync::oneshot::channel();
        let node = self.clone();
        tokio::spawn(async move { node.serve_channel(channel, Some(ready)).await });
        rx.await?;
        Ok(remote)
    }

    async fn overlay_channel(
        &self,
        connection: Connection,
        initiator: bool,
    ) -> Result<SecureChannel> {
        let (write, read) = if initiator {
            connection.open_bi().await?
        } else {
            connection.accept_bi().await?
        };
        SecureChannel::handshake(
            read,
            write,
            &self.identity,
            initiator,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Some(MediaBridge::new(connection)),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{Request, ResponseBody};
    use tokio::sync::mpsc;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "Requires reachability of the public relay and address lookup service"]
    async fn public_relay_by_contact_code() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_env("ZVONOK_TEST_LOG")
                    .unwrap_or_else(|_| "warn".into()),
            )
            .try_init();
        let path = std::env::temp_dir().join(format!("zvonok-public-{}", rand::random::<u64>()));
        let mut nodes = Vec::new();
        for name in ["origin", "recipient"] {
            let identity = Arc::new(crate::Identity::load_or_create(&path.join(name)).unwrap());
            let (requests, mut requests_rx) = mpsc::channel::<crate::node::IncomingRequest>(8);
            let (events, _) = mpsc::channel(8);
            let (disconnects, _) = mpsc::channel(8);
            let node = Node::new(identity, events, requests, disconnects);
            tokio::spawn(async move {
                while let Some(req) = requests_rx.recv().await {
                    if matches!(req.envelope.request, Request::Ping) {
                        let _ = req.reply.send(Ok(ResponseBody::Pong {
                            host_time_utc_ms: 0,
                        }));
                    }
                }
            });
            let builder = internet_builder(None, false);
            let mode = std::env::var("ZVONOK_TEST_TRANSPORT").unwrap_or_default();
            let builder = if matches!(mode.as_str(), "single-relay" | "split-relay") {
                let relay = if mode == "split-relay" && name == "recipient" {
                    iroh::defaults::prod::default_eu_relay()
                } else {
                    iroh::defaults::prod::default_na_east_relay()
                };
                builder
                    .clear_ip_transports()
                    .relay_mode(RelayMode::Custom(relay.into()))
            } else {
                builder
            };
            node.start_overlay_with(builder).await.unwrap();
            tokio::time::timeout(Duration::from_secs(18), node.overlay_online())
                .await
                .unwrap();
            nodes.push(node);
        }
        let [a, b] = nodes.as_slice() else {
            unreachable!()
        };
        let key = b.identity.public_key().to_bytes();
        let code = contact_code(&key);
        let mut result = Err(anyhow::anyhow!("Публикация адреса ещё не завершена"));
        for _ in 0..3 {
            result = a
                .connect_virtual(crate::vlan::Destination {
                    id: b.self_id,
                    key: parse_contact_code(&code),
                    lan: None,
                    relay: None,
                    relay_url: None,
                    eps: Vec::new(),
                })
                .await;
            if result.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert_eq!(result.unwrap(), b.self_id);
        let result = a
            .request(b.self_id, Request::Ping, Duration::from_secs(5))
            .await
            .unwrap();
        assert!(matches!(result, ResponseBody::Pong { .. }));
        let route = a.peers.lock()[&b.self_id]
            .media
            .as_ref()
            .unwrap()
            .route_name();
        if matches!(
            std::env::var("ZVONOK_TEST_TRANSPORT").as_deref(),
            Ok("single-relay" | "split-relay")
        ) {
            assert_eq!(route, "Ретранслятор");
        }
        println!("Маршрут: {route}");
        for node in nodes {
            let endpoint = node.overlay.lock().take().unwrap();
            endpoint.close().await;
        }
        let _ = std::fs::remove_dir_all(path);
    }
}
