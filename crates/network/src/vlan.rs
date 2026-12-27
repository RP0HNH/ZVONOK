//! Private, application-scoped addressing. Only authenticated identities are
//! routable. A short address never becomes an OS socket address.
use crate::{
    node::{Node, PeerHandle},
    overlay::{contact_code, parse_contact_code, MediaLane},
};
use anyhow::{bail, ensure, Context, Result};
use common::UserId;
use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Address(Ipv4Addr);

impl From<UserId> for Address {
    fn from(id: UserId) -> Self {
        Self(Ipv4Addr::new(10, id.0[0], id.0[1], id.0[2]))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "zv://{}", self.0)
    }
}

pub fn invitation(key: &[u8; 32]) -> String {
    format!(
        "{}/{}",
        Address::from(crypto::user_id_from_public_key(key)),
        contact_code(key)
    )
}

/// Отрезает хвосты параметров (`?relay=`/`&relay=`/`?ep=`/`&ep=`), если есть.
fn cut_relay(text: &str) -> &str {
    let mut end = text.len();
    for marker in ["?relay=", "&relay=", "?ep=", "&ep="] {
        if let Some(pos) = text.find(marker) {
            end = end.min(pos);
        }
    }
    &text[..end]
}

/// Прямые endpoint'ы из приглашения (`&ep=IP:port`, допускается несколько).
pub fn endpoints_override(text: &str) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for marker in ["?ep=", "&ep="] {
        let mut rest = text;
        while let Some(pos) = rest.find(marker) {
            let val = &rest[pos + marker.len()..];
            let val = val.split('&').next().unwrap_or(val);
            if let Ok(a) = val.parse::<SocketAddr>() {
                out.push(a);
            }
            rest = &rest[pos + marker.len()..];
        }
    }
    out
}

/// Добавляет прямые endpoint'ы в приглашение для встречного dial.
pub fn with_endpoints(link: String, eps: &[SocketAddr]) -> String {
    let mut l = link;
    for a in eps {
        let sep = if l.contains('?') { '&' } else { '?' };
        l = format!("{l}{sep}ep={a}");
    }
    l
}

/// URL своего ретранслятора из приглашения (`?relay=https://…`).
pub fn relay_override(text: &str) -> Option<String> {
    for marker in ["?relay=", "&relay="] {
        if let Some(pos) = text.find(marker) {
            let url = &text[pos + marker.len()..];
            let url = url.split('&').next().unwrap_or(url);
            if url.starts_with("https://") || url.starts_with("http://") {
                return Some(url.to_owned());
            }
        }
    }
    None
}

/// Добавляет свой ретранслятор в приглашение, чтобы оба узла шли через
/// достижимый узел без зависимости от публичного DNS/relay.
pub fn with_relay(link: String, url: &str) -> String {
    let sep = if link.contains('?') { '&' } else { '?' };
    format!("{link}{sep}relay={url}")
}

pub fn split_invitation(text: &str) -> Result<(&str, Option<u8>)> {
    let text = cut_relay(text);
    let Some((link, tag)) = text.split_once("?r=") else {
        return Ok((text, None));
    };
    ensure!(
        link.contains("/zv1-") && matches!(tag, "0" | "1" | "2" | "3"),
        "Неверное приглашение ZVONOK"
    );
    Ok((link, Some(tag.parse()?)))
}

/// A full address carries the public contact code for the first connection.
/// A short address is usable only inside a known, unambiguous directory.
pub fn resolve(
    text: &str,
    known: impl IntoIterator<Item = UserId>,
) -> Result<(UserId, Option<[u8; 32]>)> {
    let (text, _) = split_invitation(text)?;
    let value = text
        .strip_prefix("zv://")
        .context("Неверная схема адреса ZVONOK")?;
    let (host, code) = value
        .split_once('/')
        .map_or((value, None), |(host, code)| (host, Some(code)));
    let addr = Address(host.parse().context("Неверный виртуальный адрес")?);
    ensure!(addr.0.octets()[0] == 10, "Неверная сеть ZVONOK");
    if let Some(code) = code {
        let key = parse_contact_code(code).context("Неверный код друга")?;
        let id = crypto::user_id_from_public_key(&key);
        ensure!(
            Address::from(id) == addr,
            "Виртуальный адрес не совпадает с кодом друга"
        );
        return Ok((id, Some(key)));
    }
    let mut ids = known.into_iter().filter(|id| Address::from(*id) == addr);
    let id = ids.next().context(
        "Адрес пока неизвестен. Попросите друга скопировать приглашение из настроек сети.",
    )?;
    ensure!(
        ids.all(|other| other == id),
        "Адрес совпадает у нескольких профилей. Используйте полное приглашение."
    );
    Ok((id, None))
}

/// Short addresses are only aliases. All services route by the full peer ID.
#[derive(Clone, Debug)]
pub struct Destination {
    pub relay: Option<u8>,
    pub relay_url: Option<String>,
    pub eps: Vec<SocketAddr>,
    pub id: UserId,
    pub lan: Option<SocketAddr>,
    pub key: Option<[u8; 32]>,
}

impl PeerHandle {
    pub fn route_name(&self) -> &'static str {
        self.media
            .as_ref()
            .map_or("LAN", |bridge| bridge.route_name())
    }

    pub fn media_destination(
        &self,
        lane: MediaLane,
        local_port: u16,
        remote_port: u16,
    ) -> Result<SocketAddr> {
        if let Some(bridge) = &self.media {
            bridge.media_addr(lane, local_port)
        } else {
            ensure!(remote_port != 0, "Не указан порт собеседника");
            Ok(SocketAddr::new(self.addr.ip(), remote_port))
        }
    }
}

impl Node {
    pub fn is_dialing(&self, id: UserId) -> bool {
        self.dialing
            .lock()
            .get(&id)
            .is_some_and(|lock| lock.strong_count() > 0)
    }

    pub fn route(&self, id: UserId) -> Option<PeerHandle> {
        self.peers.lock().get(&id).cloned()
    }

    /// One dial per identity across explicit connects, background reconnect,
    /// call rosters and chat invitations. iroh upgrades relay paths to direct
    /// P2P automatically once UDP connectivity has been verified.
    pub async fn connect_virtual(self: &Arc<Self>, dest: Destination) -> Result<UserId> {
        let id = dest.id;
        ensure!(id != self.self_id, "Это ваш адрес");
        let lock = {
            let mut dialing = self.dialing.lock();
            dialing.retain(|_, entry| entry.strong_count() > 0);
            let slot = dialing.entry(id).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                *slot = Arc::downgrade(&lock);
                lock
            })
        };
        let _guard = lock.lock().await;
        if self.route(id).is_some_and(|p| {
            !p.tx.is_closed() && (p.media.is_none() || dest.lan.is_none())
        }) {
            return Ok(id);
        }
        if let Some(addr) = dest.lan.filter(|a| a.port() != 0) {
            match self.connect_lan(addr, Some(id)).await {
                Ok(peer) => return Ok(peer),
                Err(e)
                    if !self.is_connected(id)
                        && (dest.key.is_none() || !self.overlay_enabled()) =>
                {
                    return Err(e)
                }
                Err(e) => tracing::debug!(error=%e,"Маршрут LAN недоступен"),
            }
        }
        if self.is_connected(id) {
            return Ok(id);
        }
        let Some(key) = dest.key else {
            bail!("Нет маршрута LAN. Для первого подключения через интернет нужен код друга.")
        };
        ensure!(
            crypto::user_id_from_public_key(&key) == id,
            "Код не принадлежит выбранному профилю"
        );
        self.connect_with_hint(key, dest.relay, dest.relay_url.as_deref(), &dest.eps)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_is_stable_and_ambiguous_aliases_are_never_dialled() {
        let a = UserId([7; 32]);
        let mut b = a;
        b.0[31] = 1;
        let link = Address::from(a).to_string();
        assert_eq!(link, "zv://10.7.7.7");
        assert_eq!(resolve(&link, [a, a]).unwrap().0, a);
        assert!(resolve(&link, [a, b]).is_err());
        assert!(resolve(&link, []).is_err());
        assert!(resolve("zv://127.0.0.1", [a]).is_err());
        assert!(split_invitation("zv://10.1.1.1/zv1-x?r=https://example.org").is_err());
        assert!(resolve("zv://10.7.7.7/invalid", [a]).is_err());
    }

    #[test]
    fn invitation_endpoints_roundtrip_and_backward_compat() {
        let key = [9u8; 32];
        let base = invitation(&key);
        // Старый формат без ep работает как раньше.
        assert!(endpoints_override(&base).is_empty());
        assert!(resolve(&base, []).is_ok());
        let eps = [
            "203.0.113.7:40000".parse().unwrap(),
            "198.51.100.2:40001".parse().unwrap(),
        ];
        let link = with_endpoints(base.clone(), &eps);
        assert_eq!(endpoints_override(&link), eps.to_vec());
        // ep не мешает разбору кода/виртуального адреса.
        assert!(resolve(&link, []).is_ok());
        // Совместимость с ?r= и ?relay=.
        let with_r = format!("{base}?r=1");
        let link2 = with_endpoints(with_r.clone(), &eps);
        assert_eq!(split_invitation(&link2).unwrap().1, Some(1));
        assert_eq!(endpoints_override(&link2), eps.to_vec());
        let link3 = with_relay(link2, "https://relay.example.org");
        assert_eq!(
            relay_override(&link3).as_deref(),
            Some("https://relay.example.org")
        );
        assert_eq!(endpoints_override(&link3), eps.to_vec());
        assert!(resolve(&link3, []).is_ok());
    }
}
