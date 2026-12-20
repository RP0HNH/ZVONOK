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

/// The same switch controls both sending and receiving. A busy discovery
/// port must not prevent virtual connections or manual TCP connections.
pub async fn run(
    user_id_hex: String,
    tcp_port: u16,
    mut profile_rx: tokio::sync::watch::Receiver<(String, String)>,
    seen_tx: mpsc::Sender<SeenPeer>,
    mut enabled: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        if enabled.wait_for(|on| *on).await.is_err() {
            return;
        }
        let socket =
            bind_reusable(DISCOVERY_PORT).and_then(|s| Ok(tokio::net::UdpSocket::from_std(s)?));
        let Ok(socket) = socket else {
            tokio::select! {
                _=tokio::time::sleep(std::time::Duration::from_secs(10))=>{},
                changed=enabled.changed()=>if changed.is_err(){return;},
            }
            continue;
        };
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3));
        let mut buf = [0u8; 2048];
        loop {
            tokio::select! {
                changed=enabled.changed()=>{if changed.is_err(){return;} break;},
                _=seen_tx.closed()=>return,
                _=ticker.tick()=>{
                    let (login,status)=profile_rx.borrow_and_update().clone();
                    let a=Announce{magic:"ZVONOK-DISCOVER-1".into(), protocol_version:PROTOCOL_VERSION,
                        user_id_hex:user_id_hex.clone(), login,tcp_port,status};
                    if let Ok(bytes)=serde_json::to_vec(&a){
                        for target in broadcast_targets(){let _=socket.send_to(&bytes,target).await;}
                    }
                }
                received=socket.recv_from(&mut buf)=>{
                    let Ok((n,from))=received else {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        break;
                    };
                    let Ok(a)=serde_json::from_slice::<Announce>(&buf[..n]) else {continue};
                    if a.magic!="ZVONOK-DISCOVER-1" || a.protocol_version!=PROTOCOL_VERSION
                        || a.user_id_hex==user_id_hex || a.tcp_port==0 || common::UserId::from_hex(&a.user_id_hex).is_none() {
                        continue;
                    }
                    let _=seen_tx.try_send(SeenPeer{user_id_hex:a.user_id_hex,login:a.login,addr:from,
                        tcp_port:a.tcp_port,status:a.status,last_seen:std::time::Instant::now()});
                }
            }
        }
    }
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
