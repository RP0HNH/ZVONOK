//! Два узла с разными идентичностями и БД общаются по TCP (петлевой интерфейс).
//! Проверяются: рукопожатие и личность, идемпотентность отправки, передача
//! звезды по сети, отказ исключённому участнику, поиск на хосте.

use common::{ChatId, MessageId, OpId, UserId};
use crypto::Identity;
use messaging::Host;
use network::node::{IncomingRequest, Node};
use protocol::*;
use std::sync::Arc;
use storage::Storage;
use tokio::sync::mpsc;

struct Peer {
    node: Arc<Node>,
    host: Host,
    dir: std::path::PathBuf,
    id: UserId,
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn make_peer(tag: &str, login: &str) -> Peer {
    let dir = std::env::temp_dir().join(format!("zvonok-lan-{tag}-{}", uuid::Uuid::new_v4()));
    let identity = Arc::new(Identity::load_or_create(&dir.join("profiles")).unwrap());
    let id = identity.user_id();
    let storage = Storage::open(&dir.join("messenger.db")).unwrap();
    let host = Host::new(storage.clone(), dir.clone(), id);
    host.remember_profile(&ProfileInfo {
        user_id: id,
        login: login.into(),
        avatar_b64: String::new(),
        status: PresenceStatus::Online,
    })
    .unwrap();
    let (ev_tx, mut ev_rx) = mpsc::channel(256);
    let (req_tx, mut req_rx) = mpsc::channel(64);
    let (dc_tx, _dc_rx) = mpsc::channel(64);
    let node = Node::new(identity, ev_tx, req_tx, dc_tx);
    // обработчик запросов этого узла
    let h = Host::new(storage.clone(), dir.clone(), id);
    let me = ProfileInfo {
        user_id: id,
        login: login.into(),
        avatar_b64: String::new(),
        status: PresenceStatus::Online,
    };
    tokio::spawn(async move {
        while let Some(req) = req_rx.recv().await {
            let IncomingRequest {
                peer,
                envelope,
                reply,
            } = req;
            let result = process(&h, &me, peer, envelope.request);
            let _ = reply.send(result);
        }
    });
    tokio::spawn(async move { while ev_rx.recv().await.is_some() {} });
    Peer {
        node,
        host,
        dir,
        id,
    }
}

fn process(
    h: &Host,
    me: &ProfileInfo,
    peer: UserId,
    r: Request,
) -> Result<ResponseBody, ProtoError> {
    let map = |e: common::Error| messaging::err_response(e);
    match r {
        Request::Hello { profile, .. } => {
            h.remember_profile(&profile).unwrap();
            Ok(ResponseBody::Hello {
                relay: None,
                protocol_version: common::PROTOCOL_VERSION,
                profile: me.clone(),
            })
        }
        Request::AcceptInvite { chat_id, token } => h
            .accept_invite(peer, chat_id, &token)
            .map(|(b, _)| b)
            .map_err(map),
        Request::SendMessage {
            op_id,
            chat_id,
            message_id,
            body_md,
            reply_to,
            attachments,
        } => h
            .send_message(
                peer,
                op_id,
                chat_id,
                message_id,
                body_md,
                reply_to,
                attachments,
            )
            .map(|(b, _)| b)
            .map_err(map),
        Request::History {
            chat_id,
            before_seq,
            limit,
        } => h.history(peer, chat_id, before_seq, limit).map_err(map),
        Request::ChatInfo { chat_id, .. } => {
            h.chat_info(chat_id).map(ResponseBody::Chat).map_err(map)
        }
        Request::Search { query, chat_id } => h.search(peer, &query, chat_id).map_err(map),
        Request::TransferOwner {
            op_id,
            chat_id,
            new_owner,
            expected_version,
        } => h
            .transfer_owner(peer, op_id, chat_id, new_owner, expected_version)
            .map(|(b, _)| b)
            .map_err(map),
        Request::Kick {
            op_id,
            chat_id,
            user_id,
        } => h
            .kick(peer, op_id, chat_id, user_id)
            .map(|(b, _)| b)
            .map_err(map),
        Request::FileBegin {
            chat_id,
            attachment_id,
            name,
            size,
            sha256_hex,
        } => h
            .file_begin(peer, chat_id, &attachment_id, &name, size, &sha256_hex)
            .map_err(map),
        Request::FileChunk {
            attachment_id,
            offset,
            data_b64,
        } => h
            .file_chunk(peer, &attachment_id, offset, &data_b64)
            .map_err(map),
        Request::FileEnd { attachment_id } => h.file_end(peer, &attachment_id).map_err(map),
        Request::FileGet {
            chat_id,
            attachment_id,
            offset,
        } => h
            .file_get(peer, chat_id, &attachment_id, offset)
            .map_err(map),
        Request::Ping => Ok(ResponseBody::Pong {
            host_time_utc_ms: common::now_utc_ms(),
        }),
        _ => Err(ProtoError {
            code: ErrorCode::Invalid,
            message: "не поддерживается в тесте".into(),
        }),
    }
}

async fn connect(a: &Peer, b: &Peer, port: u16) {
    let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let peer = a.node.connect(addr).await.unwrap();
    assert_eq!(peer, b.id);
    for _ in 0..100 {
        if a.node.is_connected(peer) && b.node.is_connected(a.id) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let pa = a
        .node
        .request(
            peer,
            Request::Hello {
                relay: None,
                protocol_version: common::PROTOCOL_VERSION,
                app_version: "test".into(),
                profile: ProfileInfo {
                    user_id: a.id,
                    login: "A".into(),
                    avatar_b64: String::new(),
                    status: PresenceStatus::Online,
                },
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(matches!(pa, ResponseBody::Hello { .. }));
}

#[tokio::test]
async fn lan_message_idempotency_and_history() {
    let a = make_peer("a", "Алексей").await;
    let b = make_peer("b", "Михаил").await;
    let port = a.node.listen(0).await.unwrap();
    connect(&b, &a, port).await;

    // Алексей создаёт чат и приглашает Михаила
    let chat_id = ChatId::new();
    a.host
        .create_chat(a.id, OpId::new(), chat_id, "Общий".into(), vec![b.id])
        .unwrap();
    let invites = a.host.pending_invites_for(b.id);
    assert_eq!(invites.len(), 1);
    let token = invites[0].1.clone();

    // Михаил принимает приглашение по сети
    let resp = b
        .node
        .request(
            a.id,
            Request::AcceptInvite { chat_id, token },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
    let info = match resp {
        ResponseBody::Chat(c) => c,
        _ => panic!(),
    };
    assert_eq!(info.members.len(), 2);
    assert_eq!(info.owner_id, a.id);

    // Михаил отправляет сообщение; повтор с тем же op_id (потерянное подтверждение)
    let op = OpId::new();
    let mid = MessageId::new();
    let req = Request::SendMessage {
        op_id: op,
        chat_id,
        message_id: mid,
        body_md: "редкая контрольная фраза".into(),
        reply_to: None,
        attachments: vec![],
    };
    let r1 = b
        .node
        .request(a.id, req.clone(), std::time::Duration::from_secs(5))
        .await
        .unwrap();
    let r2 = b
        .node
        .request(a.id, req, std::time::Duration::from_secs(5))
        .await
        .unwrap();
    let m1 = match r1 {
        ResponseBody::MessageSaved { message } => message,
        _ => panic!(),
    };
    let m2 = match r2 {
        ResponseBody::MessageSaved { message } => message,
        _ => panic!(),
    };
    assert_eq!(m1.message_id, m2.message_id);
    assert_eq!(m1.seq, m2.seq);

    // в истории и поиске ровно одно сообщение
    let hist = match a.host.history(a.id, chat_id, None, 50).unwrap() {
        ResponseBody::History { messages, .. } => messages,
        _ => panic!(),
    };
    assert_eq!(hist.len(), 1);
    let hits = match b
        .node
        .request(
            a.id,
            Request::Search {
                query: "контрольная".into(),
                chat_id: Some(chat_id),
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap()
    {
        ResponseBody::Search { hits } => hits,
        _ => panic!(),
    };
    assert_eq!(hits.len(), 1);
}

#[tokio::test]
async fn lan_star_transfer_and_stale_rejection() {
    let a = make_peer("sa", "Алексей").await;
    let b = make_peer("sb", "Михаил").await;
    // хост — Михаил (создатель); Алексей подключается к нему
    let port = b.node.listen(0).await.unwrap();
    connect(&a, &b, port).await;
    let chat_id = ChatId::new();
    b.host
        .create_chat(b.id, OpId::new(), chat_id, "Проект".into(), vec![a.id])
        .unwrap();
    let token = b.host.pending_invites_for(a.id)[0].1.clone();
    a.node
        .request(
            b.id,
            Request::AcceptInvite { chat_id, token },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
    let v = b.host.chat_info(chat_id).unwrap().version;

    // владелец передаёт звезду (операция на хосте)
    b.host
        .transfer_owner(b.id, OpId::new(), chat_id, a.id, v)
        .unwrap();

    // Алексей видит новую звезду и неизменного создателя по сети
    let info = match a
        .node
        .request(
            b.id,
            Request::ChatInfo {
                chat_id,
                after_deletion: 0,
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap()
    {
        ResponseBody::Chat(c) => c,
        _ => panic!(),
    };
    assert_eq!(info.owner_id, a.id);
    assert_eq!(info.creator_id, b.id);
    let stars = info
        .members
        .iter()
        .filter(|m| m.role == Role::Owner)
        .count();
    assert_eq!(stars, 1);

    // устаревшая команда с прежней версией от нового владельца — отказ
    let err = a
        .node
        .request(
            b.id,
            Request::TransferOwner {
                op_id: OpId::new(),
                chat_id,
                new_owner: b.id,
                expected_version: v,
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Forbidden") || err.to_string().contains("VersionConflict"));

    // актуальная версия проходит
    let v2 = b.host.chat_info(chat_id).unwrap().version;
    let ok = a
        .node
        .request(
            b.id,
            Request::TransferOwner {
                op_id: OpId::new(),
                chat_id,
                new_owner: b.id,
                expected_version: v2,
            },
            std::time::Duration::from_secs(5),
        )
        .await;
    assert!(ok.is_ok());
}

#[tokio::test]
async fn lan_kicked_member_denied() {
    let a = make_peer("ka", "Алексей").await;
    let b = make_peer("kb", "Михаил").await;
    let port = a.node.listen(0).await.unwrap();
    connect(&b, &a, port).await;
    let chat_id = ChatId::new();
    a.host
        .create_chat(a.id, OpId::new(), chat_id, "Общий".into(), vec![b.id])
        .unwrap();
    let token = a.host.pending_invites_for(b.id)[0].1.clone();
    b.node
        .request(
            a.id,
            Request::AcceptInvite { chat_id, token },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
    a.host.kick(a.id, OpId::new(), chat_id, b.id).unwrap();

    let err = b
        .node
        .request(
            a.id,
            Request::History {
                chat_id,
                before_seq: None,
                limit: 50,
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Forbidden"));
    let err = b
        .node
        .request(
            a.id,
            Request::Search {
                query: "текст".into(),
                chat_id: Some(chat_id),
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Forbidden"));
    let err = b
        .node
        .request(
            a.id,
            Request::SendMessage {
                op_id: OpId::new(),
                chat_id,
                message_id: MessageId::new(),
                body_md: "после исключения".into(),
                reply_to: None,
                attachments: vec![],
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Forbidden"));
}

#[tokio::test]
async fn lan_file_window_upload_download() {
    let a = make_peer("fa", "Анна").await;
    let b = make_peer("fb", "Борис").await;
    let port = a.node.listen(0).await.unwrap();
    connect(&b, &a, port).await;

    let chat = ChatId::new();
    a.host
        .create_chat(a.id, OpId::new(), chat, "Файлы".into(), vec![b.id])
        .unwrap();
    let token = a.host.pending_invites_for(b.id)[0].1.clone();
    b.node
        .request(
            a.id,
            Request::AcceptInvite {
                chat_id: chat,
                token,
            },
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();

    // 5 МиБ + хвост: 81 блок, окно 8 — подтверждения идут не по порядку
    let size = 5 * 1024 * 1024 + 123;
    let data: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
    let src = b.dir.join("src.bin");
    std::fs::write(&src, &data).unwrap();
    let aid = uuid::Uuid::new_v4().to_string();
    let mut updates = 0u64;
    let meta = messaging::stream::upload(
        messaging::stream::Ctx {
            node: &b.node,
            local: &b.host,
            dest: a.id,
        },
        chat,
        &aid,
        "big.bin",
        &src,
        0,
        |_, _| updates += 1,
    )
    .await
    .unwrap();
    assert_eq!(meta.size, size as u64);
    assert!(updates >= 80, "прогресс должен обновляться по блокам");

    let dst = b.dir.join("dst.bin");
    messaging::stream::download(
        messaging::stream::Ctx {
            node: &b.node,
            local: &b.host,
            dest: a.id,
        },
        chat,
        &meta,
        &dst,
        0,
        |_, _| {},
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&dst).unwrap(), data);
}
