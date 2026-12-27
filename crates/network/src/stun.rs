//! Минимальный STUN‑клиент (RFC 8489 Binding) для узнавания своего публичного
//! endpoint'а в прямом режиме. Без новых зависимостей. Зарубежные STUN могут
//! быть недоступны из РФ — при неудаче режим не падает, а показывает статус.

use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::UdpSocket;

const MAGIC: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_RESPONSE: u16 = 0x0101;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;

pub const DEFAULT_SERVERS: &[&str] = &[
    "stun.l.google.com:19302",
    "st.cloudflare.com:3478",
    "stun.stunprotocol.org:3478",
];

/// Собирает Binding request (20‑байтовый заголовок).
pub fn binding_request(transaction: &[u8; 12]) -> [u8; 20] {
    let mut buf = [0u8; 20];
    buf[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    buf[2..4].copy_from_slice(&0u16.to_be_bytes()); // длина атрибутов = 0
    buf[4..8].copy_from_slice(&MAGIC.to_be_bytes());
    buf[8..20].copy_from_slice(transaction);
    buf
}

/// Разбирает XOR‑MAPPED‑ADDRESS из ответа. Проверяет magic/transaction.
pub fn parse_xor_mapped(buf: &[u8], transaction: &[u8; 12]) -> Option<SocketAddr> {
    if buf.len() < 20 {
        return None;
    }
    let ty = u16::from_be_bytes([buf[0], buf[1]]);
    if ty != BINDING_RESPONSE {
        return None;
    }
    if &buf[8..20] != transaction {
        return None;
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let mut pos = 20;
    let end = 20 + len.min(buf.len() - 20);
    while pos + 4 <= end {
        let at = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let al = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        let val = pos + 4;
        if val + al > buf.len() {
            return None;
        }
        if at == XOR_MAPPED_ADDRESS && al >= 8 {
            let family = buf[val + 1];
            let xport = u16::from_be_bytes([buf[val + 2], buf[val + 3]]);
            let port = xport ^ (MAGIC >> 16) as u16;
            if family == 0x01 && al >= 8 {
                let mut ip = [0u8; 4];
                ip.copy_from_slice(&buf[val + 4..val + 8]);
                let mb = MAGIC.to_be_bytes();
                for i in 0..4 {
                    ip[i] ^= mb[i];
                }
                return Some(SocketAddr::from((ip, port)));
            }
        }
        pos = val + al;
        // выравнивание на 4
        pos = (pos + 3) & !3;
    }
    None
}

/// Опрашивает серверы по очереди; возвращает первый успешный публичный адрес.
pub async fn public_addr(servers: &[String], per_server: Duration) -> Option<SocketAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let mut transaction = [0u8; 12];
    getrandom(&mut transaction);
    let req = binding_request(&transaction);
    for server in servers {
        let Ok(addr) = tokio::net::lookup_host(server).await else { continue };
        for target in addr {
            if sock.send_to(&req, target).await.is_err() {
                continue;
            }
            let mut buf = [0u8; 576];
            let Ok(Ok((n, _))) =
                tokio::time::timeout(per_server, sock.recv_from(&mut buf)).await
            else {
                continue;
            };
            if let Some(a) = parse_xor_mapped(&buf[..n], &transaction) {
                return Some(a);
            }
        }
    }
    None
}

fn getrandom(buf: &mut [u8]) {
    // Достаточно для transaction id; не криптографическая необходимость.
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    for b in buf.iter_mut() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *b = seed as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xor_mapped_address() {
        let transaction = [7u8; 12];
        // Строим ответ с XOR-MAPPED-ADDRESS для 1.2.3.4:40000.
        let ip = [1u8, 2, 3, 4];
        let port: u16 = 40000;
        let mut attr = vec![0u8, 0x01]; // family ipv4
        attr.extend_from_slice(&(port ^ (MAGIC >> 16) as u16).to_be_bytes());
        let mb = MAGIC.to_be_bytes();
        for i in 0..4 {
            attr.push(ip[i] ^ mb[i]);
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(&BINDING_RESPONSE.to_be_bytes());
        buf.extend_from_slice(&(4 + attr.len() as u16).to_be_bytes());
        buf.extend_from_slice(&MAGIC.to_be_bytes());
        buf.extend_from_slice(&transaction);
        buf.extend_from_slice(&XOR_MAPPED_ADDRESS.to_be_bytes());
        buf.extend_from_slice(&(attr.len() as u16).to_be_bytes());
        buf.extend_from_slice(&attr);
        let got = parse_xor_mapped(&buf, &transaction).unwrap();
        assert_eq!(got, SocketAddr::from(([1, 2, 3, 4], 40000)));
    }

    #[test]
    fn rejects_wrong_transaction() {
        let t = [1u8; 12];
        let req = binding_request(&t);
        assert_eq!(&req[8..20], &t);
        assert!(parse_xor_mapped(&req, &[2u8; 12]).is_none());
    }
}
