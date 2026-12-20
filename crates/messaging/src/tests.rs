use super::*;
use common::{ChatId, MessageId, OpId, UserId};

fn uid(n: u8) -> UserId {
    UserId([n; 32])
}

fn profile(id: UserId, login: &str) -> ProfileInfo {
    ProfileInfo {
        user_id: id,
        login: login.into(),
        avatar_b64: String::new(),
        status: PresenceStatus::Online,
    }
}

struct Stand {
    host: Host,
    dir: PathBuf,
}

impl Stand {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("zvonok-msg-test-{}", uuid::Uuid::new_v4()));
        let storage = Storage::open(&dir.join("messenger.db")).unwrap();
        let host = Host::new(storage, dir.clone(), uid(1));
        host.remember_profile(&profile(uid(1), "Алексей")).unwrap();
        host.remember_profile(&profile(uid(2), "Михаил")).unwrap();
        host.remember_profile(&profile(uid(3), "Ирина")).unwrap();
        Stand { host, dir }
    }

    fn create(&self, name: &str, invitees: Vec<UserId>) -> ChatId {
        let chat_id = ChatId::new();
        self.host
            .create_chat(uid(1), OpId::new(), chat_id, name.into(), invitees)
            .unwrap();
        chat_id
    }

    fn join(&self, chat_id: ChatId, user: UserId) {
        let invites = self.host.pending_invites_for(user);
        let token = invites
            .iter()
            .find(|(c, _)| c.chat_id == chat_id)
            .map(|(_, t)| t.clone())
            .expect("приглашение должно существовать");
        self.host.accept_invite(user, chat_id, &token).unwrap();
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn create_join_and_star() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2), uid(3)]);
    s.join(chat, uid(2));
    s.join(chat, uid(3));
    let info = s.host.chat_info(chat).unwrap();
    assert_eq!(info.owner_id, uid(1));
    assert_eq!(info.creator_id, uid(1));
    assert_eq!(info.members.len(), 3);
    let owners: Vec<_> = info
        .members
        .iter()
        .filter(|m| m.role == Role::Owner)
        .collect();
    assert_eq!(owners.len(), 1, "ровно одна звезда");
}

#[test]
fn idempotent_send_no_duplicates() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    let op = OpId::new();
    let mid = MessageId::new();
    let (b1, ev1) = s
        .host
        .send_message(uid(2), op, chat, mid, "привет".into(), None, vec![])
        .unwrap();
    assert!(matches!(b1, ResponseBody::MessageSaved { .. }));
    assert_eq!(ev1.len(), 1);
    // повтор с тем же op_id (имитация потерянного подтверждения)
    let (b2, ev2) = s
        .host
        .send_message(uid(2), op, chat, mid, "привет".into(), None, vec![])
        .unwrap();
    assert!(matches!(b2, ResponseBody::MessageSaved { .. }));
    assert!(ev2.is_empty(), "повтор не рассылает событие повторно");
    let hist = match s.host.history(uid(2), chat, None, 50).unwrap() {
        ResponseBody::History { messages, .. } => messages,
        _ => panic!(),
    };
    assert_eq!(hist.len(), 1, "в истории ровно одно сообщение");
    assert_eq!(hist[0].message_id, mid);
}

#[test]
fn transfer_owner_and_stale_version_rejected() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    let v = s.host.chat_info(chat).unwrap().version;
    let (body, _) = s
        .host
        .transfer_owner(uid(1), OpId::new(), chat, uid(2), v)
        .unwrap();
    let info = match body {
        ResponseBody::Chat(c) => c,
        _ => panic!(),
    };
    assert_eq!(info.owner_id, uid(2));
    assert_eq!(info.creator_id, uid(1), "создатель неизменен");
    // старая команда с прежней версией отклоняется
    let e = s
        .host
        .transfer_owner(uid(1), OpId::new(), chat, uid(3), v)
        .unwrap_err();
    assert!(matches!(e, Error::Forbidden | Error::VersionConflict));
    // бывший владелец потерял административные права
    let e = s
        .host
        .rename_chat(uid(1), OpId::new(), chat, "Новое".into())
        .unwrap_err();
    assert!(matches!(e, Error::Forbidden));
    // новый владелец может переименовать
    s.host
        .rename_chat(uid(2), OpId::new(), chat, "Новое".into())
        .unwrap();
}

#[test]
fn owner_cannot_leave_without_transfer() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    assert!(s.host.leave_chat(uid(1), chat).is_err());
    let v = s.host.chat_info(chat).unwrap().version;
    s.host
        .transfer_owner(uid(1), OpId::new(), chat, uid(2), v)
        .unwrap();
    s.host.leave_chat(uid(1), chat).unwrap();
    // хост продолжает обслуживать чат бывшего участника
    assert!(s.host.chat_info(chat).is_ok());
    assert!(!s.host.is_member(chat, uid(1)));
}

#[test]
fn kicked_member_denied_everything() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    s.host
        .send_message(
            uid(2),
            OpId::new(),
            chat,
            MessageId::new(),
            "текст".into(),
            None,
            vec![],
        )
        .unwrap();
    s.host.kick(uid(1), OpId::new(), chat, uid(2)).unwrap();
    assert!(matches!(
        s.host.history(uid(2), chat, None, 50).unwrap_err(),
        Error::Forbidden
    ));
    assert!(matches!(
        s.host.search(uid(2), "текст", Some(chat)).unwrap_err(),
        Error::Forbidden
    ));
    assert!(matches!(
        s.host
            .send_message(
                uid(2),
                OpId::new(),
                chat,
                MessageId::new(),
                "ещё".into(),
                None,
                vec![]
            )
            .unwrap_err(),
        Error::Forbidden
    ));
    assert!(matches!(
        s.host
            .transfer_owner(uid(2), OpId::new(), chat, uid(2), 99)
            .unwrap_err(),
        Error::Forbidden
    ));
    assert!(matches!(
        s.host
            .file_get(uid(2), chat, "несуществующий", 0)
            .unwrap_err(),
        Error::Forbidden
    ));
}

#[test]
fn search_cyrillic_case_insensitive_and_edit_updates_index() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    let mid = MessageId::new();
    s.host
        .send_message(
            uid(1),
            OpId::new(),
            chat,
            mid,
            "Редкая Контрольная Фраза".into(),
            None,
            vec![],
        )
        .unwrap();
    let hits = match s.host.search(uid(2), "контрольная", None).unwrap() {
        ResponseBody::Search { hits } => hits,
        _ => panic!(),
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message_id, mid);
    // правка обновляет индекс
    s.host
        .edit_message(uid(1), OpId::new(), chat, mid, "совершенно иное".into())
        .unwrap();
    let hits = match s.host.search(uid(2), "контрольная", None).unwrap() {
        ResponseBody::Search { hits } => hits,
        _ => panic!(),
    };
    assert!(hits.is_empty());
    let hits = match s.host.search(uid(2), "иное", None).unwrap() {
        ResponseBody::Search { hits } => hits,
        _ => panic!(),
    };
    assert_eq!(hits.len(), 1);
}

#[test]
fn non_author_cannot_edit_or_delete() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    let mid = MessageId::new();
    s.host
        .send_message(uid(1), OpId::new(), chat, mid, "моё".into(), None, vec![])
        .unwrap();
    assert!(matches!(
        s.host
            .edit_message(uid(2), OpId::new(), chat, mid, "чужое".into())
            .unwrap_err(),
        Error::Forbidden
    ));
    assert!(matches!(
        s.host
            .delete_message(uid(2), OpId::new(), chat, mid)
            .unwrap_err(),
        Error::Forbidden
    ));
}

#[test]
fn delete_chat_requires_owner_and_confirmation() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    let other = s.create("Проект", vec![]);
    s.join(chat, uid(2));
    assert!(s
        .host
        .delete_chat(uid(2), OpId::new(), chat, "Общий")
        .is_err());
    assert!(s
        .host
        .delete_chat(uid(1), OpId::new(), chat, "Не то имя")
        .is_err());
    s.host
        .delete_chat(uid(1), OpId::new(), chat, "Общий")
        .unwrap();
    assert!(s.host.chat_info(chat).is_err());
    assert!(s.host.chat_info(other).is_ok(), "другие чаты не затронуты");
}

#[test]
fn file_upload_publish_and_checksum() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    let data = "содержимое вложения".as_bytes().to_vec();
    let hash = hex::encode(Sha256::digest(&data));
    let aid = uuid::Uuid::new_v4().to_string();
    s.host
        .file_begin(
            uid(2),
            chat,
            &aid,
            "..\\evil//отчёт.txt",
            data.len() as u64,
            &hash,
        )
        .unwrap();
    let b64 = B64.encode(&data);
    s.host.file_chunk(uid(2), &aid, 0, &b64).unwrap();
    let resp = s.host.file_end(uid(2), &aid).unwrap();
    match &resp {
        ResponseBody::FilePublished { meta } => {
            assert_eq!(meta.name, "отчёт.txt");
            assert_eq!(meta.sha256_hex, hash);
        }
        _ => panic!(),
    }
    // имя файла очищено от путей
    let got = match s.host.file_get(uid(1), chat, &aid, 0).unwrap() {
        ResponseBody::FileData { data_b64, done, .. } => {
            assert!(done);
            B64.decode(data_b64).unwrap()
        }
        _ => panic!(),
    };
    assert_eq!(got, data);
    // поиск по имени файла
    let hits = match s.host.search(uid(1), "отчёт", None).unwrap() {
        ResponseBody::Search { hits } => hits,
        _ => panic!(),
    };
    assert!(hits.iter().any(|h| h.kind == HitKind::FileName));
    let ResponseBody::FilePublished { meta } = resp else {
        unreachable!()
    };
    let mid = MessageId::new();
    s.host
        .send_message(
            uid(2),
            OpId::new(),
            chat,
            mid,
            String::new(),
            None,
            vec![meta],
        )
        .unwrap();
    s.host
        .delete_message(uid(1), OpId::new(), chat, mid)
        .unwrap();
    let deleted = s.host.deletions_after(chat, 0).unwrap();
    assert_eq!(deleted[0].1, mid);
    assert!(s
        .host
        .deletions_after(chat, deleted[0].0)
        .unwrap()
        .is_empty());
    assert!(s.host.file_get(uid(2), chat, &aid, 0).is_err());
    assert!(!s
        .host
        .attachments_dir(chat)
        .join(format!("{aid}_отчёт.txt"))
        .exists());
    let ResponseBody::Search { hits } = s.host.search(uid(2), "отчёт", None).unwrap() else {
        panic!()
    };
    assert!(hits.is_empty());
}

#[test]
fn corrupted_upload_not_published() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![]);
    let aid = uuid::Uuid::new_v4().to_string();
    s.host
        .file_begin(
            uid(1),
            chat,
            &aid,
            "f.bin",
            4,
            "0000000000000000000000000000000000000000000000000000000000000000",
        )
        .unwrap();
    s.host
        .file_chunk(uid(1), &aid, 0, &B64.encode(b"data"))
        .unwrap();
    assert!(s.host.file_end(uid(1), &aid).is_err());
    assert!(!s.host.attachment_published(chat, &aid));
}

#[test]
fn file_chunks_out_of_order_and_duplicate() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.join(chat, uid(2));
    let chunk = limits::FILE_CHUNK_BYTES;
    let data: Vec<u8> = (0..chunk * 3).map(|i| (i % 251) as u8).collect();
    let hash = hex::encode(Sha256::digest(&data));
    let aid = uuid::Uuid::new_v4().to_string();
    s.host
        .file_begin(uid(2), chat, &aid, "f.bin", data.len() as u64, &hash)
        .unwrap();
    // окно передачи: блоки приходят не по порядку (третий, первый, второй)
    s.host
        .file_chunk(
            uid(2),
            &aid,
            (chunk * 2) as u64,
            &B64.encode(&data[chunk * 2..]),
        )
        .unwrap();
    s.host
        .file_chunk(uid(2), &aid, 0, &B64.encode(&data[..chunk]))
        .unwrap();
    s.host
        .file_chunk(
            uid(2),
            &aid,
            chunk as u64,
            &B64.encode(&data[chunk..chunk * 2]),
        )
        .unwrap();
    // повторная запись того же блока идемпотентна
    s.host
        .file_chunk(uid(2), &aid, 0, &B64.encode(&data[..chunk]))
        .unwrap();
    match s.host.file_end(uid(2), &aid).unwrap() {
        ResponseBody::FilePublished { meta } => assert_eq!(meta.sha256_hex, hash),
        _ => panic!("ожидалась публикация"),
    }
}

#[test]
fn file_missing_chunk_not_published() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![]);
    let chunk = limits::FILE_CHUNK_BYTES;
    let data: Vec<u8> = (0..chunk * 3).map(|i| (i % 251) as u8).collect();
    let hash = hex::encode(Sha256::digest(&data));
    let aid = uuid::Uuid::new_v4().to_string();
    s.host
        .file_begin(uid(1), chat, &aid, "f.bin", data.len() as u64, &hash)
        .unwrap();
    s.host
        .file_chunk(uid(1), &aid, 0, &B64.encode(&data[..chunk]))
        .unwrap();
    s.host
        .file_chunk(
            uid(1),
            &aid,
            (chunk * 2) as u64,
            &B64.encode(&data[chunk * 2..]),
        )
        .unwrap();
    // середина не доставлена: дыра из нулей не проходит контрольную сумму
    assert!(s.host.file_end(uid(1), &aid).is_err());
    assert!(!s.host.attachment_published(chat, &aid));
}

#[test]
fn blocked_user_cannot_request_or_join() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![uid(2)]);
    s.host.block(uid(2), true).unwrap();
    assert!(s
        .host
        .friend_request(uid(2), profile(uid(2), "Михаил"))
        .is_err());
    let token = s.host.pending_invites_for(uid(2))[0].1.clone();
    assert!(s.host.accept_invite(uid(2), chat, &token).is_err());
}

#[test]
fn history_pagination() {
    let s = Stand::new();
    let chat = s.create("Общий", vec![]);
    for i in 0..120 {
        s.host
            .send_message(
                uid(1),
                OpId::new(),
                chat,
                MessageId::new(),
                format!("msg {i}"),
                None,
                vec![],
            )
            .unwrap();
    }
    let (messages, has_more) = match s.host.history(uid(1), chat, None, 50).unwrap() {
        ResponseBody::History { messages, has_more } => (messages, has_more),
        _ => panic!(),
    };
    assert_eq!(messages.len(), 50);
    assert!(has_more);
    assert_eq!(messages.last().unwrap().seq, 120);
    let first_seq = messages[0].seq;
    let (older, _) = match s.host.history(uid(1), chat, Some(first_seq), 50).unwrap() {
        ResponseBody::History { messages, has_more } => (messages, has_more),
        _ => panic!(),
    };
    assert_eq!(older.len(), 50);
    assert!(older.last().unwrap().seq < first_seq);
    let path = s.host.data_dir.join("history.json");
    std::fs::create_dir_all(&s.host.data_dir).unwrap();
    s.host.export_history(&path).unwrap();
    let dump: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let rows = dump[chat.to_string()]["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 120);
    assert_eq!(rows[0]["seq"], 1);
    assert_eq!(rows[119]["seq"], 120);
}

#[test]
fn fts_injection_is_neutralized() {
    let q = sanitize_fts("привет\" OR 1=1 --");
    // операторы и спецсимволы экранированы: токены только в кавычках, без = и --
    assert!(!q.contains('='));
    assert!(!q.contains("--"));
    assert!(q
        .split_whitespace()
        .all(|t| t.starts_with('"') && t.ends_with("*")));
    let s = Stand::new();
    let chat = s.create("Общий", vec![]);
    s.host
        .send_message(
            uid(1),
            OpId::new(),
            chat,
            MessageId::new(),
            "привет мир".into(),
            None,
            vec![],
        )
        .unwrap();
    // запрос со служебными символами не вызывает ошибку SQL
    s.host.search(uid(1), "привет\" OR 1=1 --", None).unwrap();
}

#[test]
fn invitation_is_single_use_and_addressed() {
    let s = Stand::new();
    let chat = s.create("Чат", vec![uid(2)]);
    let token = s.host.pending_invites_for(uid(2))[0].1.clone();
    assert!(s.host.pending_invites_for(uid(3)).is_empty());
    assert!(s.host.accept_invite(uid(3), chat, &token).is_err());
    s.host.accept_invite(uid(2), chat, &token).unwrap();
    assert!(s.host.accept_invite(uid(2), chat, &token).is_err());
}
#[test]
fn friends_require_consent_and_matching_identity() {
    let s = Stand::new();
    let p = profile(uid(2), "Вера");
    assert!(s.host.friend_request(uid(3), p.clone()).is_err());
    assert!(s.host.friend_accepted(uid(2), p.clone()).is_err());
    s.host.outgoing_request(uid(2)).unwrap();
    s.host.friend_accepted(uid(2), p).unwrap();
    assert_eq!(s.host.friends_list().len(), 1);
}

#[test]
fn crossed_requests_remain_visible_until_confirmed() {
    for outgoing_first in [true, false] {
        let s = Stand::new();
        let other = profile(uid(2), "Вера");
        if outgoing_first {
            s.host.outgoing_request(uid(2)).unwrap();
        }
        s.host.friend_request(uid(2), other.clone()).unwrap();
        s.host.outgoing_request(uid(2)).unwrap();
        s.host.friend_request(uid(2), other.clone()).unwrap();
        let pending = s.host.incoming_friend_requests();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].login, "Вера");
        assert!(s.host.friends_list().is_empty());
        if outgoing_first {
            s.host
                .friend_response(uid(2), true, profile(uid(1), "Анна"))
                .unwrap();
        } else {
            s.host.friend_accepted(uid(2), other).unwrap();
        }
        assert!(s.host.incoming_friend_requests().is_empty());
        assert_eq!(s.host.friends_list().len(), 1);
    }
}
