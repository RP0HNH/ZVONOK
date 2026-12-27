//! One explicitly joined IPv4 network. Its owner talks to each admitted peer.
//! No forwarding between peers, no route into the physical network.
use super::*;
use crate::adapter;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Id = [u8; 16];

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Config {
    pub id: Id,
    pub name: String,
    pub ip: [u8; 4],
    pub members: Vec<(UserId, u8)>,
}
impl Config {
    fn host(&self, peer: UserId) -> Option<u8> {
        self.members.iter().find(|m| m.0 == peer).map(|m| m.1)
    }
    pub(super) fn accepts(&self, peer: UserId, msg: &[u8]) -> bool {
        msg.len() >= 48
            && msg[4..20] == self.id
            && adapter::allowed(&msg[20..], self.ip, true)
            && self.host(peer) == Some(msg[35])
    }
}
#[derive(Default)]
pub struct State {
    pub name: String,
    pub invitation: Option<(UserId, Config)>,
    pub version: Option<u32>,
    pub status: String,
    pub task: Option<tokio::task::JoinHandle<()>>,
    pub ready: HashMap<UserId, Instant>,
    generation: u64,
    last_refresh: Option<Instant>,
    pub received: u64,
    pub sent: u64,
}
impl State {
    pub fn active(&self, peer: UserId) -> bool {
        self.version.is_some()
            && self
                .ready
                .get(&peer)
                .is_some_and(|t| t.elapsed() < Duration::from_secs(12))
    }
    fn pause(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.version = None;
        self.ready.clear();
        self.status = "Отключено".into();
    }
}

pub enum Command {
    Create,
    Invite(UserId),
    Accept,
    Decline,
    Resume,
    Pause,
    Remove(UserId),
    Leave,
}
fn trusted(c: &Core, peer: UserId) -> bool {
    c.friends.iter().any(|f| f.profile.user_id == peer) && !c.host.is_blocked(peer)
}

fn send(c: &Core, peer: UserId, id: Id, action: NetworkAction) {
    let node = c.node.clone();
    tokio::spawn(async move {
        let _ = node
            .request(
                peer,
                Request::VirtualNetwork { id, action },
                Duration::from_secs(4),
            )
            .await;
    });
}

pub fn refresh(c: &mut Core) {
    if c.adapter.version.is_none()
        || c.adapter
            .last_refresh
            .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
    {
        return;
    }
    if let Some(net) = &c.settings.network {
        for &(peer, _) in &net.members {
            if trusted(c, peer) && c.node.is_connected(peer) {
                send(c, peer, net.id, NetworkAction::Ready { host: net.ip[3] });
            }
        }
        c.adapter.last_refresh = Some(Instant::now());
    }
}

pub fn receive(
    c: &mut Core,
    peer: UserId,
    id: Id,
    action: NetworkAction,
) -> Result<(), common::Error> {
    use common::Error::Forbidden;
    if !trusted(c, peer) {
        return Err(Forbidden);
    }
    match action {
        NetworkAction::Invite { name, ip } => {
            if !adapter::valid(ip)
                || ip[3] < 2
                || name.trim().is_empty()
                || name.chars().count() > 40
                || name.chars().any(char::is_control)
                || c.settings.network.is_some()
                || c.adapter.invitation.is_some()
            {
                return Err(Forbidden);
            }
            c.adapter.invitation = Some((
                peer,
                Config {
                    id,
                    name,
                    ip,
                    members: vec![(peer, 1)],
                },
            ));
            c.toast(
                "Приглашение в сеть Windows • Настройки → Сеть",
                ToastKind::Info,
            );
        }
        NetworkAction::Ready { host } => {
            let net = c
                .settings
                .network
                .as_ref()
                .filter(|n| n.id == id && n.host(peer) == Some(host))
                .ok_or(Forbidden)?;
            if c.adapter.version.is_some() && !c.adapter.active(peer) {
                send(c, peer, id, NetworkAction::Ready { host: net.ip[3] });
            }
            c.adapter.ready.insert(peer, Instant::now());
        }
        NetworkAction::Leave => {
            if c.adapter
                .invitation
                .as_ref()
                .is_some_and(|(p, n)| *p == peer && n.id == id)
            {
                c.adapter.invitation = None;
            }
            if c.settings.network.as_ref().is_some_and(|n| n.id == id) {
                forget(c, peer);
            }
        }
    }
    Ok(())
}

pub fn forget(c: &mut Core, peer: UserId) {
    if c.adapter.invitation.as_ref().is_some_and(|i| i.0 == peer) {
        c.adapter.invitation = None
    }
    c.adapter.ready.remove(&peer);
    if let Some(net) = &mut c.settings.network {
        if net.host(peer).is_none() {
            return;
        }
        net.members.retain(|m| m.0 != peer);
        if net.ip[3] != 1 {
            c.adapter.pause();
            c.settings.network = None;
        }
        c.save_settings();
    }
}

pub fn command(core: &Arc<Mutex<Core>>, cmd: Command) {
    let mut c = core.lock();
    match cmd {
        Command::Pause => {
            c.adapter.pause();
            return;
        }
        Command::Leave => {
            c.adapter.pause();
            if let Some(net) = c.settings.network.take() {
                for (p, _) in net.members {
                    send(&c, p, net.id, NetworkAction::Leave)
                }
            }
            c.save_settings();
            return;
        }
        Command::Remove(p) => {
            if let Some(net) = &c.settings.network {
                send(&c, p, net.id, NetworkAction::Leave)
            }
            forget(&mut c, p);
            return;
        }
        Command::Decline => {
            if let Some((p, net)) = c.adapter.invitation.take() {
                send(&c, p, net.id, NetworkAction::Leave)
            }
            return;
        }
        Command::Invite(peer) => {
            if !trusted(&c, peer) || !c.node.is_connected(peer) {
                return;
            }
            let Some(net) = c.settings.network.as_mut().filter(|n| n.ip[3] == 1) else {
                return;
            };
            let host = if let Some(h) = net.host(peer) {
                h
            } else {
                if net.members.len() >= 32 {
                    return;
                }
                let h = (2..=254)
                    .find(|h| !net.members.iter().any(|m| m.1 == *h))
                    .unwrap();
                net.members.push((peer, h));
                h
            };
            let mut ip = net.ip;
            ip[3] = host;
            let action = NetworkAction::Invite {
                name: net.name.clone(),
                ip,
            };
            let id = net.id;
            c.save_settings();
            let node = c.node.clone();
            let core = core.clone();
            tokio::spawn(async move {
                let delivered = matches!(
                    node.request(
                        peer,
                        Request::VirtualNetwork { id, action },
                        Duration::from_secs(5)
                    )
                    .await,
                    Ok(ResponseBody::Accepted)
                );
                let mut c = core.lock();
                if delivered {
                    c.toast("Приглашение в сеть Windows доставлено", ToastKind::Info)
                } else {
                    c.toast(
                        "Нет подтверждения. Проверьте версию и участие друга в другой сети",
                        ToastKind::Error,
                    )
                }
            });
            return;
        }
        Command::Create => {
            if c.settings.network.is_some() || c.adapter.invitation.is_some() {
                return;
            }
            let name = c.adapter.name.trim().to_owned();
            if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
                return;
            }
            let ip = match adapter::choose() {
                Ok(ip) => ip,
                Err(e) => {
                    c.adapter.status = e.to_string();
                    return;
                }
            };
            c.settings.network = Some(Config {
                id: *uuid::Uuid::new_v4().as_bytes(),
                name,
                ip,
                members: vec![],
            });
        }
        Command::Accept => {
            let Some((p, net)) = c.adapter.invitation.take() else {
                return;
            };
            if !trusted(&c, p) || c.settings.network.is_some() {
                return;
            }
            c.settings.network = Some(net);
        }
        Command::Resume => {}
    }
    if c.adapter.task.is_some() {
        return;
    }
    let Some(ip) = c.settings.network.as_ref().map(|n| n.ip) else {
        return;
    };
    c.save_settings();
    c.adapter.status = "Ожидание UAC и запуска Wintun…".into();
    c.adapter.last_refresh = None;
    let shared = core.clone();
    let generation = c.adapter.generation;
    c.adapter.task = Some(tokio::spawn(async move {
        let err = run(&shared, ip, generation).await.unwrap_err();
        let mut c = shared.lock();
        if c.adapter.generation != generation {
            return;
        }
        c.adapter.ready.clear();
        c.adapter.version = None;
        c.adapter.status = format!("Адаптер недоступен. {err:#}");
        c.adapter.task = None;
        c.repaint();
    }));
}

async fn run(core: &Arc<Mutex<Core>>, ip: [u8; 4], generation: u64) -> Result<()> {
    let (pipe, version) = adapter::open(ip).await?;
    let mut incoming = {
        let mut c = core.lock();
        anyhow::ensure!(c.adapter.generation == generation, "Запуск отменён");
        c.adapter.version = Some(version);
        c.adapter.status = format!("Wintun {}.{} • подключён", version >> 16, version & 65535);
        refresh(&mut c);
        c.repaint();
        c.node.attach_adapter()
    };
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let from_windows = async {
        let mut buf = [0u8; 1500];
        loop {
            let n = reader.read_u16_le().await? as usize;
            anyhow::ensure!((28..=1500).contains(&n), "Длина пакета");
            reader.read_exact(&mut buf[..n]).await?;
            if !adapter::allowed(&buf[..n], ip, false) {
                continue;
            }
            let mut c = core.lock();
            anyhow::ensure!(c.adapter.generation == generation, "Сеть отключена");
            let Some(net) = &c.settings.network else {
                anyhow::bail!("Сеть закрыта")
            };
            let Some(&(peer, _)) = net.members.iter().find(|m| m.1 == buf[19]) else {
                continue;
            };
            if c.adapter.active(peer)
                && trusted(&c, peer)
                && c.node.send_ip(peer, net.id, &buf[..n])
            {
                c.adapter.sent += 1
            }
        }
    };
    let to_windows = async {
        while let Some((peer, msg)) = incoming.recv().await {
            {
                let c = core.lock();
                anyhow::ensure!(c.adapter.generation == generation, "Сеть отключена");
                if !c.adapter.active(peer)
                    || !c
                        .settings
                        .network
                        .as_ref()
                        .is_some_and(|n| n.accepts(peer, &msg))
                    || !trusted(&c, peer)
                {
                    continue;
                }
            }
            let mut frame = msg;
            let n = frame.len() - 20;
            frame[18..20].copy_from_slice(&(n as u16).to_le_bytes());
            writer.write_all(&frame[18..]).await?;
            core.lock().adapter.received += 1;
        }
        anyhow::bail!("Канал адаптера закрыт")
    };
    tokio::select! {r=from_windows=>r,r=to_windows=>r}
}
