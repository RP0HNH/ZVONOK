//! Two‑hop relay: первый хоп — HTTP CONNECT‑прокси на «белом» IP, второй хоп —
//! зарубежный iroh‑relay. Клиент dial‑ит relay через прокси (iroh proxy_url),
//! поэтому для оператора виден только разрешённый первый хоп.
//!
//! Запуск первого хопа на белом VPS: `zvonok.exe --hop1 0.0.0.0:443`.
//! Для сетей с проверкой IP+SNI поставьте прокси за TLS с разрешённым SNI.

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub async fn run_hop1(listen: &str) -> Result<()> {
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("hop1 bind {listen}"))?;
    serve(listener).await
}

pub async fn serve(listener: TcpListener) -> Result<()> {
    tracing::info!(listen=%listener.local_addr()?, "hop1 (CONNECT proxy) запущен");
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(async move {
            if let Err(e) = handle(stream).await {
                tracing::debug!(error=%e, "hop1 сессия завершена");
            }
        });
    }
}

async fn handle(mut client: TcpStream) -> Result<()> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    // Читаем заголовок CONNECT до \r\n\r\n.
    loop {
        let n = client.read(&mut tmp).await?;
        if n == 0 {
            anyhow::bail!("клиент закрыл соединение");
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 16 * 1024 {
            anyhow::bail!("заголовок слишком большой");
        }
    }
    let end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..end]);
    let leftover = buf[end..].to_vec();
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "CONNECT" || target.is_empty() {
        let _ = client
            .write_all(b"HTTP/1.1 405 Only CONNECT\r\n\r\n")
            .await;
        anyhow::bail!("не CONNECT");
    }
    let mut upstream = TcpStream::connect(target)
        .await
        .with_context(|| format!("hop1 connect {target}"))?;
    client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    // Байты после заголовка (например TLS ClientHello) не теряем.
    if !leftover.is_empty() {
        upstream.write_all(&leftover).await?;
    }
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}
