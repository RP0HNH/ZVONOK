//! Окнная передача вложений: несколько блоков одновременно «в полёте»
//! (потоковая передача с окном вместо «блок → ждём ACK»).
//! TCP надёжен и упорядочен, приёмник пишет по смещению, поэтому подтверждения
//! могут приходить в любом порядке; целостность гарантирует SHA-256 на хосте.

use crate::Host;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use common::{limits, ChatId, UserId};
use network::node::Node;
use protocol::{AttachmentMeta, Request, ResponseBody};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Сколько блоков одновременно «в полёте».
pub const WINDOW: usize = 8;

async fn request(
    node: &Arc<Node>,
    local: &Host,
    dest: UserId,
    req: Request,
) -> Result<ResponseBody> {
    if local.self_id != dest {
        return node.request(dest, req, Duration::from_secs(30)).await;
    }
    let host = local.clone();
    let me = host.self_id;
    tokio::task::spawn_blocking(move || match req {
        Request::FileBegin {
            chat_id,
            attachment_id,
            name,
            size,
            sha256_hex,
        } => host.file_begin(me, chat_id, &attachment_id, &name, size, &sha256_hex),
        Request::FileChunk {
            attachment_id,
            offset,
            data_b64,
        } => host.file_chunk(me, &attachment_id, offset, &data_b64),
        Request::FileEnd { attachment_id } => host.file_end(me, &attachment_id),
        Request::FileGet {
            chat_id,
            attachment_id,
            offset,
        } => host.file_get(me, chat_id, &attachment_id, offset),
        _ => Err(common::Error::Forbidden),
    })
    .await?
    .map_err(anyhow::Error::from)
}

async fn rate_pause(rate_kbps: u32, remote: bool, bytes: usize) {
    if rate_kbps > 0 && remote {
        tokio::time::sleep(Duration::from_secs_f64(
            bytes as f64 * 8.0 / (rate_kbps as f64 * 1000.0),
        ))
        .await;
    }
}

/// Контекст передачи: узел, локальный хост и адресат.
pub struct Ctx<'a> {
    pub node: &'a Arc<Node>,
    pub local: &'a Host,
    pub dest: UserId,
}

/// Загрузка файла на хост чата окном блоков.
pub async fn upload(
    ctx: Ctx<'_>,
    chat: ChatId,
    attachment_id: &str,
    name: &str,
    path: &Path,
    rate_kbps: u32,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<AttachmentMeta> {
    let (node, local, dest) = (ctx.node, ctx.local, ctx.dest);
    let (file, size, sha256_hex) = tokio::task::spawn_blocking({
        let path = path.to_path_buf();
        move || -> Result<_> {
            use std::io::Seek;
            let mut file = std::fs::File::open(&path)?;
            let size = file.metadata()?.len();
            ensure!(
                (1..=limits::MAX_ATTACHMENT_BYTES).contains(&size),
                "Допустимый размер от 1 байта до 512 МБ"
            );
            let mut hash = Sha256::new();
            ensure!(
                std::io::copy(&mut file, &mut hash)? == size,
                "Файл изменился"
            );
            file.rewind()?;
            Ok((file, size, hex::encode(hash.finalize())))
        }
    })
    .await??;
    let mut file = tokio::fs::File::from_std(file);
    let begin = request(
        node,
        local,
        dest,
        Request::FileBegin {
            chat_id: chat,
            attachment_id: attachment_id.to_string(),
            name: name.to_string(),
            size,
            sha256_hex: sha256_hex.clone(),
        },
    )
    .await?;
    ensure!(
        matches!(begin, ResponseBody::FileBegin { accepted: true }),
        "Загрузка отклонена"
    );

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut buf = vec![0u8; limits::FILE_CHUNK_BYTES];
    let mut sent = 0u64;
    let mut done = 0u64;
    let mut inflight = 0usize;
    while done < size {
        while inflight < WINDOW && sent < size {
            let n = buf.len().min((size - sent) as usize);
            file.read_exact(&mut buf[..n]).await?;
            let offset = sent;
            let end = sent + n as u64;
            let req = Request::FileChunk {
                attachment_id: attachment_id.to_string(),
                offset,
                data_b64: B64.encode(&buf[..n]),
            };
            let remote = dest != local.self_id;
            let (node, local, tx) = (node.clone(), local.clone(), tx.clone());
            tokio::spawn(async move {
                let r = request(&node, &local, dest, req).await;
                let _ = tx.send((offset, n as u64, r));
            });
            sent = end;
            inflight += 1;
            rate_pause(rate_kbps, remote, n).await;
        }
        let (offset, len, r) = rx.recv().await.context("канал подтверждений закрыт")?;
        inflight -= 1;
        let body = r?;
        ensure!(
            matches!(body, ResponseBody::FileChunkAck { next_offset } if next_offset == offset + len),
            "Нет подтверждения блока"
        );
        done += len;
        on_progress(done, size);
    }
    let reply = request(
        node,
        local,
        dest,
        Request::FileEnd {
            attachment_id: attachment_id.to_string(),
        },
    )
    .await?;
    match reply {
        ResponseBody::FilePublished { meta }
            if meta.size == size
                && meta.sha256_hex == sha256_hex
                && meta.attachment_id == attachment_id =>
        {
            Ok(meta)
        }
        _ => anyhow::bail!("Файл не прошёл проверку"),
    }
}

/// Скачивание вложения с хоста окном блоков; только проверенный файл
/// попадает в выбранный путь.
pub async fn download(
    ctx: Ctx<'_>,
    chat: ChatId,
    meta: &AttachmentMeta,
    dest_path: &Path,
    rate_kbps: u32,
    on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    ensure!(
        (1..=limits::MAX_ATTACHMENT_BYTES).contains(&meta.size),
        "Недопустимый размер файла"
    );
    let part = dest_path.with_file_name(format!(".{}.part", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::File::create_new(&part)
        .await
        .context("Не удалось создать временный файл")?;
    let result = receive(ctx, chat, meta, &mut file, rate_kbps, on_progress).await;
    drop(file);
    let result = match result {
        Ok(()) => tokio::fs::rename(&part, dest_path)
            .await
            .map_err(anyhow::Error::from),
        err => err,
    };
    if result.is_err() {
        let _ = tokio::fs::remove_file(part).await;
    }
    result
}

async fn receive(
    ctx: Ctx<'_>,
    chat: ChatId,
    meta: &AttachmentMeta,
    file: &mut tokio::fs::File,
    rate_kbps: u32,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    let (node, local, dest) = (ctx.node, ctx.local, ctx.dest);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut sent = 0u64;
    let mut written = 0u64;
    let mut inflight = 0usize;
    let mut pending: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let mut hash = Sha256::new();
    while written < meta.size {
        while inflight < WINDOW && sent < meta.size {
            let offset = sent;
            let req = Request::FileGet {
                chat_id: chat,
                attachment_id: meta.attachment_id.clone(),
                offset,
            };
            let remote = dest != local.self_id;
            let (node, local, tx) = (node.clone(), local.clone(), tx.clone());
            tokio::spawn(async move {
                let r = request(&node, &local, dest, req).await;
                let _ = tx.send((offset, r));
            });
            sent += limits::FILE_CHUNK_BYTES as u64;
            inflight += 1;
            rate_pause(rate_kbps, remote, limits::FILE_CHUNK_BYTES).await;
        }
        let (offset, r) = rx.recv().await.context("канал данных закрыт")?;
        inflight -= 1;
        let ResponseBody::FileData {
            data_b64,
            total_size,
            done,
        } = r?
        else {
            anyhow::bail!("Хост не вернул данные")
        };
        let buf = B64.decode(data_b64)?;
        let end = offset + buf.len() as u64;
        ensure!(
            total_size == meta.size
                && (1..=limits::FILE_CHUNK_BYTES).contains(&buf.len())
                && end <= meta.size
                && done == (end == meta.size),
            "Неверный размер блока"
        );
        pending.insert(offset, buf);
        while let Some(buf) = pending.remove(&written) {
            hash.update(&buf);
            file.write_all(&buf).await?;
            written += buf.len() as u64;
            on_progress(written, meta.size);
        }
    }
    ensure!(
        hex::encode(hash.finalize()) == meta.sha256_hex,
        "Контрольная сумма не совпадает"
    );
    file.flush().await?;
    Ok(())
}
