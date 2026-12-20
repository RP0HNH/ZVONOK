//! Обнаружение в LAN: UDP-анонсы на широковещательные адреса выбранной сети.
//! Работает без интернета, DNS и внешних сервисов. Если обнаружение недоступно
//! (изоляция клиентов, запрет broadcast), приложение предлагает ручной ввод
//! IP:порт — этот путь не зависит от discovery.

use anyhow::Result;
use common::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use tokio::sync::mpsc;

pub const DISCOVERY_PORT: u16 = 47777;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Announce {
    pub magic: String,
    pub protocol_version: u32,
    pub user_id_hex: String,
    pub login: String,
    pub tcp_port: u16,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct SeenPeer {
    pub user_id_hex: String,
    pub login: String,
    pub addr: SocketAddr,
    pub tcp_port: u16,
    pub status: String,
    pub last_seen: std::time::Instant,
}

fn bind_reusable(port: u16) -> Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_broadcast(true)?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    sock.set_nonblocking(true)?;
    Ok(sock.into())
}

/// Запускает анонсы и приём. `profile_rx` даёт актуальные логин/статус.
pub fn start(
    user_id_hex: String,
    tcp_port: u16,
    mut profile_rx: tokio::sync::watch::Receiver<(String, String)>,
    seen_tx: mpsc::Sender<SeenPeer>,
) -> Result<()> {
    let sock = bind_reusable(DISCOVERY_PORT)?;
    let sock = std::sync::Arc::new(tokio::net::UdpSocket::from_std(sock)?);
    let send_sock = sock.clone();

    // Приём анонсов.
    {
        let sock = sock.clone();
        let self_id = user_id_hex.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((n, from)) = sock.recv_from(&mut buf).await {
                if let Ok(a) = serde_json::from_slice::<Announce>(&buf[..n]) {
                    if a.magic != "ZVONOK-DISCOVER-1"
                        || a.protocol_version != PROTOCOL_VERSION
                        || a.user_id_hex == self_id
                    {
                        continue;
                    }
                    let _ = seen_tx
                        .send(SeenPeer {
                            user_id_hex: a.user_id_hex,
                            login: a.login,
                            addr: from,
                            tcp_port: a.tcp_port,
                            status: a.status,
                            last_seen: std::time::Instant::now(),
                        })
                        .await;
                }
            }
        });
    }

    // Периодические анонсы.
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3));
        loop {
            ticker.tick().await;
            let (login, status) = profile_rx.borrow_and_update().clone();
            let a = Announce {
                magic: "ZVONOK-DISCOVER-1".into(),
                protocol_version: PROTOCOL_VERSION,
                user_id_hex: user_id_hex.clone(),
                login,
                tcp_port,
                status,
            };
            let Ok(bytes) = serde_json::to_vec(&a) else {
                continue;
            };
            let targets = broadcast_targets();
            for t in targets {
                let _ = send_sock.send_to(&bytes, t).await;
            }
        }
    });
    Ok(())
}

/// Локальные IPv4-адреса машины (без loopback) — для показа пользователю
/// и копирования адреса «IP:порт» при добавлении в друзья.
pub fn local_ipv4_addresses() -> Vec<Ipv4Addr> {
    let mut out = vec![];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for i in ifaces {
            if let if_addrs::IfAddr::V4(v4) = i.addr {
                if !v4.ip.is_loopback() && !out.contains(&v4.ip) {
                    out.push(v4.ip);
                }
            }
        }
    }
    out
}

fn broadcast_targets() -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::BROADCAST,
        DISCOVERY_PORT,
    ))];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for i in ifaces {
            if let if_addrs::IfAddr::V4(v4) = i.addr {
                if !v4.ip.is_loopback() {
                    if let Some(b) = v4.broadcast {
                        out.push(SocketAddr::V4(SocketAddrV4::new(b, DISCOVERY_PORT)));
                    }
                }
            }
        }
    }
    out
}
