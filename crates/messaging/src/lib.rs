//! Операции чата на ПК создателя (хосте): права, идемпотентность, поиск, файлы.
//!
//! Все проверки полномочий выполняются здесь по аутентифицированному `peer`
//! (идентификатор из Noise-сессии), а не по полям запроса. Каждая изменяющая
//! операция с `op_id` журналируется в `ops`: повтор с тем же ID возвращает
//! результат первой записи и не создаёт дубликатов.

use anyhow::Result;
use base64::Engine;
use common::{limits, ChatId, Error, MessageId, OpId, UserId};
use protocol::*;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use storage::Storage;

pub mod stream;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

#[derive(Clone, Debug)]
pub enum EventTarget {
    User(UserId),
    ChatMembers(ChatId),
    Local,
}

#[derive(Clone, Debug)]
pub struct OutEvent {
    pub to: EventTarget,
    pub event: Event,
}

fn ev(to: EventTarget, event: Event) -> OutEvent {
    OutEvent { to, event }
}

pub fn err_response(e: Error) -> ProtoError {
    let code = match e {
        Error::Forbidden => ErrorCode::Forbidden,
        Error::NotFound => ErrorCode::NotFound,
        Error::VersionConflict => ErrorCode::VersionConflict,
        Error::Invalid(_) => ErrorCode::Invalid,
        Error::HostUnavailable => ErrorCode::Internal,
        Error::Internal(_) => ErrorCode::Internal,
    };
    ProtoError {
        code,
        message: e.to_string(),
    }
}

#[derive(Clone)]
pub struct Host {
    pub storage: Storage,
    pub data_dir: PathBuf,
    pub self_id: UserId,
    /// Мастер-ключ шифрования вложений на диске; [0;32] = без шифрования (тесты).
    pub vault_key: [u8; 32],
}

impl Host {
    pub fn new(storage: Storage, data_dir: PathBuf, self_id: UserId) -> Self {
        Host {
            storage,
            data_dir,
            self_id,
            vault_key: [0; 32],
        }
    }

    pub fn with_vault(mut self, key: [u8; 32]) -> Self {
        self.vault_key = key;
        self
    }

    fn vault_on(&self) -> bool {
        self.vault_key != [0; 32]
    }

    pub fn remember_profile(&self, p: &ProfileInfo) -> Result<()> {
        let conn = self.storage.lock();
        let now = common::now_utc_ms();
        conn.execute(
            "INSERT INTO users(user_id, login, avatar_b64, status, first_seen_ms, last_seen_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(user_id) DO UPDATE SET
               login = excluded.login, avatar_b64 = excluded.avatar_b64,
               status = excluded.status, last_seen_ms = excluded.last_seen_ms",
            rusqlite::params![
                p.user_id.to_hex(),
                p.login,
                p.avatar_b64,
                format!("{:?}", p.status),
                now
            ],
        )?;
        Ok(())
    }

    pub fn chat_info(&self, chat_id: ChatId) -> Result<ChatInfo, Error> {
        let conn = self.storage.lock();
        chat_info_conn(&conn, chat_id, self.self_id)
    }

    pub fn is_member(&self, chat_id: ChatId, user: UserId) -> bool {
        let conn = self.storage.lock();
        conn.query_row(
            "SELECT 1 FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
            rusqlite::params![chat_id.0.to_string(), user.to_hex()],
            |_| Ok(()),
        )
        .is_ok()
    }

    fn require_member(&self, chat_id: ChatId, user: UserId) -> Result<(), Error> {
        if self.is_member(chat_id, user) {
            Ok(())
        } else {
            Err(Error::Forbidden)
        }
    }

    fn require_owner(&self, chat_id: ChatId, user: UserId) -> Result<ChatInfo, Error> {
        let info = self.chat_info(chat_id)?;
        if info.owner_id != user {
            return Err(Error::Forbidden);
        }
        Ok(info)
    }

    fn op_result(&self, op_id: OpId) -> Option<ResponseBody> {
        let conn = self.storage.lock();
        conn.query_row(
            "SELECT result_json FROM ops WHERE op_id = ?1",
            [op_id.0.to_string()],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    }

    fn record_op(
        conn: &rusqlite::Connection,
        op_id: OpId,
        chat_id: Option<ChatId>,
        kind: &str,
        body: &ResponseBody,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO ops(op_id, chat_id, kind, result_json, created_ms) VALUES(?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                op_id.0.to_string(),
                chat_id.map(|c| c.0.to_string()),
                kind,
                serde_json::to_string(body)?,
                common::now_utc_ms()
            ],
        )?;
        Ok(())
    }

    // ---------- чаты ----------

    pub fn create_chat(
        &self,
        creator: UserId,
        op_id: OpId,
        chat_id: ChatId,
        name: String,
        invitees: Vec<UserId>,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        if creator != self.self_id {
            return Err(Error::Forbidden);
        }
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > limits::MAX_CHAT_NAME_CHARS {
            return Err(Error::Invalid("название чата".into()));
        }
        let mut events = vec![];
        let body = {
            let mut conn = self.storage.lock();
            let tx = conn.transaction().map_err(internal)?;
            let now = common::now_utc_ms();
            tx.execute(
                "INSERT INTO chats(chat_id, creator_id, owner_id, name, created_ms)
                 VALUES(?1, ?2, ?2, ?3, ?4)",
                rusqlite::params![chat_id.0.to_string(), creator.to_hex(), name, now],
            )
            .map_err(internal)?;
            tx.execute(
                "INSERT INTO chat_members(chat_id, user_id, joined_ms) VALUES(?1, ?2, ?3)",
                rusqlite::params![chat_id.0.to_string(), creator.to_hex(), now],
            )
            .map_err(internal)?;
            let info = chat_info_conn(&tx, chat_id, self.self_id)?;
            for invitee in invitees.iter().filter(|u| **u != creator) {
                let token = crypto::random_token();
                tx.execute(
                    "INSERT INTO invites(token, chat_id, created_ms, expires_ms, recipient) VALUES(?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        token,
                        chat_id.0.to_string(),
                        now,
                        now + 7 * 24 * 3600 * 1000, invitee.to_hex() ],
                )
                .map_err(internal)?;
                events.push(ev(
                    EventTarget::User(*invitee),
                    Event::ChatInvite {
                        chat: info.clone(),
                        token,
                    },
                ));
            }
            let body = ResponseBody::Chat(info);
            Self::record_op(&tx, op_id, Some(chat_id), "create_chat", &body).map_err(internal)?;
            tx.commit().map_err(internal)?;
            body
        };
        Ok((body, events))
    }

    pub fn invite_to_chat(
        &self,
        peer: UserId,
        chat_id: ChatId,
        user_id: UserId,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        let info = self.require_owner(chat_id, peer)?;
        if self.is_blocked(user_id) {
            return Err(Error::Forbidden);
        }
        let token = crypto::random_token();
        let now = common::now_utc_ms();
        {
            let conn = self.storage.lock();
            conn.execute(
                "INSERT INTO invites(token, chat_id, created_ms, expires_ms, recipient) VALUES(?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![token, chat_id.0.to_string(), now, now + 7 * 24 * 3600 * 1000, user_id.to_hex() ],
            )
            .map_err(internal)?;
        }
        Ok((
            ResponseBody::Accepted,
            vec![ev(
                EventTarget::User(user_id),
                Event::ChatInvite { chat: info, token },
            )],
        ))
    }

    pub fn accept_invite(
        &self,
        peer: UserId,
        chat_id: ChatId,
        token: &str,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        if self.is_blocked(peer) {
            return Err(Error::Forbidden);
        }
        let now = common::now_utc_ms();
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        let changed = tx.execute(
            "UPDATE invites SET revoked=1 WHERE token=?1 AND chat_id=?2 AND revoked=0 AND expires_ms>?3 AND recipient=?4",
            rusqlite::params![token, chat_id.to_string(), now, peer.to_hex()],
        ).map_err(internal)?;
        if changed != 1 {
            return Err(Error::Forbidden);
        }
        let count: i64 = tx
            .query_row(
                "SELECT count(*) FROM chat_members WHERE chat_id = ?1",
                [chat_id.0.to_string()],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if count >= limits::MAX_MEMBERS as i64 {
            return Err(Error::Invalid("чат заполнен".into()));
        }
        tx.execute(
            "INSERT INTO chat_members(chat_id, user_id, joined_ms) VALUES(?1, ?2, ?3)
             ON CONFLICT DO NOTHING",
            rusqlite::params![chat_id.0.to_string(), peer.to_hex(), now],
        )
        .map_err(internal)?;
        tx.execute(
            "UPDATE chats SET version = version + 1 WHERE chat_id = ?1",
            [chat_id.0.to_string()],
        )
        .map_err(internal)?;
        let info = chat_info_conn(&tx, chat_id, self.self_id)?;
        tx.commit().map_err(internal)?;
        Ok((
            ResponseBody::Chat(info.clone()),
            vec![ev(
                EventTarget::ChatMembers(chat_id),
                Event::ChatUpdated { chat: info },
            )],
        ))
    }

    pub fn decline_invite(
        &self,
        peer: UserId,
        chat_id: ChatId,
        token: &str,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        self.storage
            .lock()
            .execute(
                "UPDATE invites SET revoked=1 WHERE chat_id=?1 AND token=?2 AND recipient=?3",
                rusqlite::params![chat_id.to_string(), token, peer.to_hex()],
            )
            .map_err(internal)?;
        Ok((ResponseBody::Accepted, vec![]))
    }

    pub fn pending_invites_for(&self, user: UserId) -> Vec<(ChatInfo, String)> {
        let conn = self.storage.lock();
        let now = common::now_utc_ms();
        let mut stmt = match conn.prepare(
            "SELECT i.chat_id, i.token FROM invites i
             WHERE i.recipient = ?2 AND i.revoked = 0 AND i.expires_ms > ?1
               AND NOT EXISTS (SELECT 1 FROM chat_members m WHERE m.chat_id = i.chat_id AND m.user_id = ?2)",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let rows: Vec<(String, String)> = stmt
            .query_map(rusqlite::params![now, user.to_hex()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map(|it| it.filter_map(|x| x.ok()).collect())
            .unwrap_or_default();
        rows.into_iter()
            .filter_map(|(cid, token)| {
                let chat_id = ChatId(uuid::Uuid::parse_str(&cid).ok()?);
                let info = chat_info_conn(&conn, chat_id, self.self_id).ok()?;
                Some((info, token))
            })
            .collect()
    }

    // ---------- сообщения ----------

    #[allow(clippy::too_many_arguments)]
    pub fn send_message(
        &self,
        peer: UserId,
        op_id: OpId,
        chat_id: ChatId,
        message_id: MessageId,
        body_md: String,
        reply_to: Option<MessageId>,
        attachments: Vec<AttachmentMeta>,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        self.require_member(chat_id, peer)?;
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        if body_md.len() > limits::MAX_MESSAGE_BYTES {
            return Err(Error::Invalid("сообщение слишком длинное".into()));
        }
        if body_md.trim().is_empty() && attachments.is_empty() {
            return Err(Error::Invalid("пустое сообщение".into()));
        }
        for a in &attachments {
            if self.storage.lock().query_row("SELECT 1 FROM attachments WHERE chat_id=?1 AND attachment_id=?2 AND published=1 AND message_id IS NULL AND name=?3 AND size=?4 AND sha256_hex=?5 AND uploader=?6",rusqlite::params![chat_id.to_string(),a.attachment_id,a.name,a.size,a.sha256_hex,peer.to_hex()], |_|Ok(())).is_err() {
                return Err(Error::Invalid("вложение не опубликовано".into()));
            }
        }
        let author_login = self.login_of(peer);
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        let seq: i64 = tx
            .query_row(
                "SELECT next_seq FROM chats WHERE chat_id = ?1",
                [chat_id.0.to_string()],
                |r| r.get(0),
            )
            .map_err(|_| Error::NotFound)?;
        let now = common::now_utc_ms();
        tx.execute(
            "INSERT INTO messages(message_id, chat_id, seq, author_id, body_md, reply_to, created_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                message_id.0.to_string(),
                chat_id.0.to_string(),
                seq,
                peer.to_hex(),
                body_md,
                reply_to.map(|m| m.0.to_string()),
                now
            ],
        )
        .map_err(internal)?;
        tx.execute(
            "UPDATE chats SET next_seq = next_seq + 1 WHERE chat_id = ?1",
            [chat_id.0.to_string()],
        )
        .map_err(internal)?;
        for a in &attachments {
            tx.execute(
                "UPDATE attachments SET message_id = ?1 WHERE attachment_id = ?2 AND chat_id = ?3",
                rusqlite::params![
                    message_id.0.to_string(),
                    a.attachment_id,
                    chat_id.0.to_string()
                ],
            )
            .map_err(internal)?;
        }
        let msg = Message {
            message_id,
            chat_id,
            seq,
            author_id: peer,
            author_login,
            body_md,
            reply_to,
            created_utc_ms: now,
            edited_utc_ms: None,
            attachments,
        };
        let body = ResponseBody::MessageSaved {
            message: msg.clone(),
        };
        Self::record_op(&tx, op_id, Some(chat_id), "send", &body).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok((
            body,
            vec![ev(
                EventTarget::ChatMembers(chat_id),
                Event::NewMessage { message: msg },
            )],
        ))
    }

    pub fn edit_message(
        &self,
        peer: UserId,
        op_id: OpId,
        chat_id: ChatId,
        message_id: MessageId,
        body_md: String,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        self.require_member(chat_id, peer)?;
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        if body_md.len() > limits::MAX_MESSAGE_BYTES {
            return Err(Error::Invalid("сообщение слишком длинное".into()));
        }
        let now = common::now_utc_ms();
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        let author: String = tx
            .query_row(
                "SELECT author_id FROM messages WHERE message_id = ?1 AND chat_id = ?2 AND deleted = 0",
                rusqlite::params![message_id.0.to_string(), chat_id.0.to_string()],
                |r| r.get(0),
            )
            .map_err(|_| Error::NotFound)?;
        if author != peer.to_hex() {
            return Err(Error::Forbidden);
        }
        tx.execute(
            "UPDATE messages SET body_md = ?1, edited_ms = ?2 WHERE message_id = ?3",
            rusqlite::params![body_md, now, message_id.0.to_string()],
        )
        .map_err(internal)?;
        let body = ResponseBody::Accepted;
        Self::record_op(&tx, op_id, Some(chat_id), "edit", &body).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok((
            body,
            vec![ev(
                EventTarget::ChatMembers(chat_id),
                Event::MessageEdited {
                    chat_id,
                    message_id,
                    body_md,
                    edited_utc_ms: now,
                },
            )],
        ))
    }

    pub fn deletions_after(
        &self,
        chat_id: ChatId,
        after: i64,
    ) -> Result<Vec<(i64, MessageId)>, Error> {
        let conn = self.storage.lock();
        let mut stmt=conn.prepare("SELECT revision,message_id FROM message_deletions WHERE chat_id=?1 AND revision>?2 ORDER BY revision LIMIT 1024").map_err(internal)?;
        let rows = stmt
            .query_map(rusqlite::params![chat_id.to_string(), after], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(internal)?;
        rows.map(|row| {
            let (revision, id) = row.map_err(internal)?;
            Ok((
                revision,
                MessageId(uuid::Uuid::parse_str(&id).map_err(internal)?),
            ))
        })
        .collect()
    }

    pub fn delete_message(
        &self,
        peer: UserId,
        op_id: OpId,
        chat_id: ChatId,
        message_id: MessageId,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        self.require_member(chat_id, peer)?;
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        let author: String = tx
            .query_row(
                "SELECT author_id FROM messages WHERE message_id = ?1 AND chat_id = ?2 AND deleted = 0",
                rusqlite::params![message_id.0.to_string(), chat_id.0.to_string()],
                |r| r.get(0),
            )
            .map_err(|_| Error::NotFound)?;
        let owner: String = tx
            .query_row(
                "SELECT owner_id FROM chats WHERE chat_id=?1",
                [chat_id.to_string()],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if author != peer.to_hex() && owner != peer.to_hex() {
            return Err(Error::Forbidden);
        }
        tx.execute(
            "UPDATE messages SET deleted = 1, body_md = '' WHERE message_id = ?1",
            [message_id.0.to_string()],
        )
        .map_err(internal)?;
        let mid = message_id.0.to_string();
        tx.execute(
            "INSERT INTO message_deletions(chat_id,message_id) VALUES(?1,?2)",
            [&chat_id.to_string(), &mid],
        )
        .map_err(internal)?;
        let paths = {
            let mut stmt = tx
                .prepare("SELECT rel_path FROM attachments WHERE message_id=?1")
                .map_err(internal)?;
            let rows = stmt
                .query_map([&mid], |r| r.get::<_, String>(0))
                .map_err(internal)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(internal)?
        };
        tx.execute("DELETE FROM attachments_fts WHERE attachment_id IN (SELECT attachment_id FROM attachments WHERE message_id=?1)",[&mid]).map_err(internal)?;
        tx.execute("DELETE FROM attachments WHERE message_id=?1", [&mid])
            .map_err(internal)?;
        let body = ResponseBody::Accepted;
        Self::record_op(&tx, op_id, Some(chat_id), "delete_msg", &body).map_err(internal)?;
        tx.commit().map_err(internal)?;
        drop(conn);
        for rel in paths {
            let path = self.data_dir.join(rel);
            if path.parent() == Some(self.attachments_dir(chat_id).as_path()) {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok((
            body,
            vec![ev(
                EventTarget::ChatMembers(chat_id),
                Event::MessageDeleted {
                    chat_id,
                    message_id,
                },
            )],
        ))
    }

    pub fn history(
        &self,
        peer: UserId,
        chat_id: ChatId,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<ResponseBody, Error> {
        self.require_member(chat_id, peer)?;
        let limit = limit.clamp(1, limits::HISTORY_PAGE);
        let conn = self.storage.lock();
        let mut stmt = conn
            .prepare(
                "SELECT m.message_id, m.seq, m.author_id, u.login, m.body_md, m.reply_to,
                        m.created_ms, m.edited_ms
                 FROM messages m LEFT JOIN users u ON u.user_id = m.author_id
                 WHERE m.chat_id = ?1 AND m.deleted = 0 AND (?2 IS NULL OR m.seq < ?2)
                 ORDER BY m.seq DESC LIMIT ?3",
            )
            .map_err(internal)?;
        let mut rows: Vec<Message> = stmt
            .query_map(
                rusqlite::params![chat_id.0.to_string(), before_seq, limit as i64 + 1],
                |r| row_to_message(r, chat_id),
            )
            .map_err(internal)?
            .filter_map(|x| x.ok())
            .collect();
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        rows.reverse();
        for m in &mut rows {
            m.attachments = attachments_of(&conn, chat_id, m.message_id);
        }
        Ok(ResponseBody::History {
            messages: rows,
            has_more,
        })
    }

    pub fn export_history(&self, path: &std::path::Path) -> Result<()> {
        let mut dump = serde_json::Map::new();
        for info in self.hosted_chats() {
            let mut all = Vec::new();
            let mut before = None;
            loop {
                let ResponseBody::History { messages, has_more } =
                    self.history(self.self_id, info.chat_id, before, limits::HISTORY_PAGE)?
                else {
                    anyhow::bail!("Нет истории")
                };
                before = messages.first().map(|m| m.seq);
                all.extend(messages.into_iter().rev());
                if !has_more || before.is_none() {
                    break;
                }
            }
            all.reverse();
            dump.insert(
                info.chat_id.to_string(),
                serde_json::json!({"info":info,"messages":all}),
            );
        }
        let mut writer = std::io::BufWriter::new(std::fs::File::create(path)?);
        serde_json::to_writer_pretty(&mut writer, &dump)?;
        std::io::Write::flush(&mut writer)?;
        Ok(())
    }

    pub fn search(
        &self,
        peer: UserId,
        query: &str,
        chat_id: Option<ChatId>,
    ) -> Result<ResponseBody, Error> {
        let fts_query = sanitize_fts(query);
        if fts_query.is_empty() {
            return Ok(ResponseBody::Search { hits: vec![] });
        }
        if let Some(cid) = chat_id {
            self.require_member(cid, peer)?;
        }
        let conn = self.storage.lock();
        let mut hits = vec![];
        let chat_filter = chat_id.map(|c| c.0.to_string());
        {
            let mut stmt = conn
                .prepare(
                    "SELECT m.chat_id, c.name, m.message_id, m.seq, u.login,
                            snippet(messages_fts, 0, '[', ']', '…', 12)
                     FROM messages_fts
                     JOIN messages m ON m.rowid = messages_fts.rowid
                     JOIN chats c ON c.chat_id = m.chat_id
                     LEFT JOIN users u ON u.user_id = m.author_id
                     JOIN chat_members cm ON cm.chat_id = m.chat_id AND cm.user_id = ?1
                     WHERE messages_fts MATCH ?2 AND m.deleted = 0
                       AND (?3 IS NULL OR m.chat_id = ?3)
                     ORDER BY rank LIMIT 40",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(
                    rusqlite::params![peer.to_hex(), fts_query, chat_filter],
                    |r| {
                        Ok(SearchHit {
                            chat_id: ChatId(
                                uuid::Uuid::parse_str(&r.get::<_, String>(0)?).unwrap(),
                            ),
                            chat_name: r.get(1)?,
                            message_id: MessageId(
                                uuid::Uuid::parse_str(&r.get::<_, String>(2)?).unwrap(),
                            ),
                            seq: r.get(3)?,
                            author_login: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                            snippet: r.get(5)?,
                            kind: HitKind::Message,
                        })
                    },
                )
                .map_err(internal)?;
            hits.extend(rows.filter_map(|x| x.ok()));
        }
        {
            let mut stmt = conn
                .prepare(
                    "SELECT f.chat_id, c.name, at.message_id, m.seq, f.name
                     FROM attachments_fts f
                     JOIN attachments at ON at.attachment_id = f.attachment_id
                     JOIN chats c ON c.chat_id = f.chat_id
                     LEFT JOIN messages m ON m.message_id = at.message_id
                     JOIN chat_members cm ON cm.chat_id = f.chat_id AND cm.user_id = ?1
                     WHERE attachments_fts MATCH ?2 AND at.published = 1 AND COALESCE(m.deleted,0)=0
                       AND (?3 IS NULL OR f.chat_id = ?3)
                     LIMIT 20",
                )
                .map_err(internal)?;
            let rows = stmt
                .query_map(
                    rusqlite::params![peer.to_hex(), fts_query, chat_filter],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    },
                )
                .map_err(internal)?;
            for row in rows.filter_map(|x| x.ok()) {
                let cid = ChatId(uuid::Uuid::parse_str(&row.0).unwrap());
                let mid = row
                    .2
                    .and_then(|s| uuid::Uuid::parse_str(&s).ok())
                    .map(MessageId)
                    .unwrap_or_default();
                hits.push(SearchHit {
                    chat_id: cid,
                    chat_name: row.1,
                    message_id: mid,
                    seq: row.3.unwrap_or(0),
                    author_login: String::new(),
                    snippet: row.4,
                    kind: HitKind::FileName,
                });
            }
        }
        Ok(ResponseBody::Search { hits })
    }

    // ---------- права и звезда ----------

    pub fn transfer_owner(
        &self,
        peer: UserId,
        op_id: OpId,
        chat_id: ChatId,
        new_owner: UserId,
        expected_version: u64,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        let info = self.require_owner(chat_id, peer)?;
        if info.version != expected_version {
            return Err(Error::VersionConflict);
        }
        if !self.is_member(chat_id, new_owner) {
            return Err(Error::Invalid("получатель не состоит в чате".into()));
        }
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        // Повторная проверка владельца и версии внутри транзакции:
        // конкурирующая команда не пройдёт.
        let (owner, version): (String, u64) = tx
            .query_row(
                "SELECT owner_id, version FROM chats WHERE chat_id = ?1",
                [chat_id.0.to_string()],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .map_err(|_| Error::NotFound)?;
        if owner != peer.to_hex() || version != expected_version {
            return Err(Error::VersionConflict);
        }
        tx.execute(
            "UPDATE chats SET owner_id = ?1, version = version + 1 WHERE chat_id = ?2",
            rusqlite::params![new_owner.to_hex(), chat_id.0.to_string()],
        )
        .map_err(internal)?;
        let info = chat_info_conn(&tx, chat_id, self.self_id)?;
        let body = ResponseBody::Chat(info.clone());
        Self::record_op(&tx, op_id, Some(chat_id), "transfer", &body).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok((
            body,
            vec![ev(
                EventTarget::ChatMembers(chat_id),
                Event::ChatUpdated { chat: info },
            )],
        ))
    }

    pub fn kick(
        &self,
        peer: UserId,
        op_id: OpId,
        chat_id: ChatId,
        user_id: UserId,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        self.require_owner(chat_id, peer)?;
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        if user_id == peer {
            return Err(Error::Invalid("нельзя исключить себя".into()));
        }
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        tx.execute(
            "DELETE FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
            rusqlite::params![chat_id.0.to_string(), user_id.to_hex()],
        )
        .map_err(internal)?;
        tx.execute(
            "UPDATE chats SET version = version + 1 WHERE chat_id = ?1",
            [chat_id.0.to_string()],
        )
        .map_err(internal)?;
        let info = chat_info_conn(&tx, chat_id, self.self_id)?;
        let body = ResponseBody::Accepted;
        Self::record_op(&tx, op_id, Some(chat_id), "kick", &body).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok((
            body,
            vec![
                ev(EventTarget::User(user_id), Event::Kicked { chat_id }),
                ev(
                    EventTarget::ChatMembers(chat_id),
                    Event::ChatUpdated { chat: info },
                ),
            ],
        ))
    }

    pub fn leave_chat(
        &self,
        peer: UserId,
        chat_id: ChatId,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        self.require_member(chat_id, peer)?;
        let info = self.chat_info(chat_id)?;
        if info.owner_id == peer && info.members.len() > 1 {
            return Err(Error::Invalid(
                "сначала передайте права владельца другому участнику".into(),
            ));
        }
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        tx.execute(
            "DELETE FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
            rusqlite::params![chat_id.0.to_string(), peer.to_hex()],
        )
        .map_err(internal)?;
        tx.execute(
            "UPDATE chats SET version = version + 1 WHERE chat_id = ?1",
            [chat_id.0.to_string()],
        )
        .map_err(internal)?;
        let info = chat_info_conn(&tx, chat_id, self.self_id)?;
        tx.commit().map_err(internal)?;
        Ok((
            ResponseBody::Accepted,
            vec![ev(
                EventTarget::ChatMembers(chat_id),
                Event::ChatUpdated { chat: info },
            )],
        ))
    }

    pub fn delete_chat(
        &self,
        peer: UserId,
        op_id: OpId,
        chat_id: ChatId,
        confirm_name: &str,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        let info = self.require_owner(chat_id, peer)?;
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        if confirm_name != info.name {
            return Err(Error::Invalid(
                "название чата не совпадает с подтверждением".into(),
            ));
        }
        let members: Vec<UserId> = info.members.iter().map(|m| m.user_id).collect();
        {
            let mut conn = self.storage.lock();
            let tx = conn.transaction().map_err(internal)?;
            tx.execute(
                "DELETE FROM message_delivery WHERE message_id IN
                 (SELECT message_id FROM messages WHERE chat_id = ?1)",
                [chat_id.0.to_string()],
            )
            .map_err(internal)?;
            tx.execute(
                "DELETE FROM attachments_fts WHERE chat_id = ?1",
                [chat_id.0.to_string()],
            )
            .map_err(internal)?;
            tx.execute(
                "DELETE FROM chats WHERE chat_id = ?1",
                [chat_id.0.to_string()],
            )
            .map_err(internal)?;
            let body = ResponseBody::Accepted;
            Self::record_op(&tx, op_id, Some(chat_id), "delete_chat", &body).map_err(internal)?;
            tx.commit().map_err(internal)?;
        }
        let dir = self.attachments_dir(chat_id);
        let _ = std::fs::remove_dir_all(dir);
        Ok((
            ResponseBody::Accepted,
            members
                .into_iter()
                .map(|u| ev(EventTarget::User(u), Event::ChatDeleted { chat_id }))
                .collect(),
        ))
    }

    pub fn rename_chat(
        &self,
        peer: UserId,
        op_id: OpId,
        chat_id: ChatId,
        name: String,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        self.require_owner(chat_id, peer)?;
        if let Some(prev) = self.op_result(op_id) {
            return Ok((prev, vec![]));
        }
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > limits::MAX_CHAT_NAME_CHARS {
            return Err(Error::Invalid("название чата".into()));
        }
        let mut conn = self.storage.lock();
        let tx = conn.transaction().map_err(internal)?;
        tx.execute(
            "UPDATE chats SET name = ?1, version = version + 1 WHERE chat_id = ?2",
            rusqlite::params![name, chat_id.0.to_string()],
        )
        .map_err(internal)?;
        let info = chat_info_conn(&tx, chat_id, self.self_id)?;
        let body = ResponseBody::Chat(info.clone());
        Self::record_op(&tx, op_id, Some(chat_id), "rename", &body).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok((
            body,
            vec![ev(
                EventTarget::ChatMembers(chat_id),
                Event::ChatUpdated { chat: info },
            )],
        ))
    }

    // ---------- друзья и блокировки ----------

    pub fn is_blocked(&self, user: UserId) -> bool {
        let conn = self.storage.lock();
        conn.query_row(
            "SELECT 1 FROM blocks WHERE user_id = ?1",
            [user.to_hex()],
            |_| Ok(()),
        )
        .is_ok()
    }

    pub fn friend_request(
        &self,
        peer: UserId,
        profile: ProfileInfo,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        if profile.user_id != peer || self.is_blocked(peer) || peer == self.self_id {
            return Err(Error::Forbidden);
        }
        self.remember_profile(&profile).map_err(internal)?;
        let conn = self.storage.lock();
        let already: bool = conn
            .query_row(
                "SELECT 1 FROM friends WHERE user_id = ?1",
                [peer.to_hex()],
                |_| Ok(()),
            )
            .is_ok();
        if already {
            return Ok((ResponseBody::Accepted, vec![]));
        }
        conn.execute(
            "INSERT INTO friend_requests(user_id, direction, login, avatar_b64, created_ms)
             VALUES(?1, 'in', ?2, ?3, ?4)
             ON CONFLICT(user_id) DO UPDATE SET
                 direction=CASE WHEN direction='out' THEN 'both' ELSE direction END,
                 login=excluded.login, avatar_b64=excluded.avatar_b64",
            rusqlite::params![
                peer.to_hex(),
                profile.login,
                profile.avatar_b64,
                common::now_utc_ms()
            ],
        )
        .map_err(internal)?;
        Ok((
            ResponseBody::Accepted,
            vec![ev(EventTarget::Local, Event::FriendRequest { profile })],
        ))
    }

    pub fn friend_response(
        &self,
        peer: UserId,
        accept: bool,
        self_profile: ProfileInfo,
    ) -> Result<(ResponseBody, Vec<OutEvent>), Error> {
        let conn = self.storage.lock();
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM friend_requests WHERE user_id = ?1 AND direction IN ('in','both')",
                [peer.to_hex()],
                |_| Ok(()),
            )
            .is_ok();
        if !exists {
            return Err(Error::NotFound);
        }
        conn.execute(
            "DELETE FROM friend_requests WHERE user_id = ?1",
            [peer.to_hex()],
        )
        .map_err(internal)?;
        let mut events = vec![];
        if accept {
            conn.execute(
                "INSERT INTO friends(user_id, added_ms) VALUES(?1, ?2) ON CONFLICT DO NOTHING",
                rusqlite::params![peer.to_hex(), common::now_utc_ms()],
            )
            .map_err(internal)?;
            events.push(ev(
                EventTarget::User(peer),
                Event::FriendAccepted {
                    profile: self_profile,
                },
            ));
        }
        Ok((ResponseBody::Accepted, events))
    }

    pub fn outgoing_request(&self, user: UserId) -> Result<()> {
        anyhow::ensure!(!self.is_blocked(user), "Пользователь заблокирован");
        self.storage.lock().execute(
            "INSERT INTO friend_requests(user_id,direction,login,created_ms)
        VALUES(?1,'out','',?2) ON CONFLICT(user_id) DO UPDATE SET direction='both'
        WHERE direction='in'",
            rusqlite::params![user.to_hex(), common::now_utc_ms()],
        )?;
        Ok(())
    }

    pub fn friend_accepted(&self, peer: UserId, profile: ProfileInfo) -> Result<()> {
        anyhow::ensure!(
            profile.user_id == peer && !self.is_blocked(peer),
            "Недопустимый профиль"
        );
        let requested: bool = self.storage.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM friend_requests WHERE user_id=?1 AND direction IN ('out','both'))",
            [peer.to_hex()],
            |r| r.get(0),
        )?;
        anyhow::ensure!(requested, "Нет исходящего запроса");
        self.remember_profile(&profile)?;
        let conn = self.storage.lock();
        conn.execute(
            "INSERT INTO friends(user_id, added_ms) VALUES(?1, ?2) ON CONFLICT DO NOTHING",
            rusqlite::params![peer.to_hex(), common::now_utc_ms()],
        )?;
        conn.execute(
            "DELETE FROM friend_requests WHERE user_id = ?1",
            [peer.to_hex()],
        )?;
        Ok(())
    }

    pub fn friend_remove(&self, peer: UserId) -> Result<ResponseBody, Error> {
        let conn = self.storage.lock();
        conn.execute("DELETE FROM friends WHERE user_id = ?1", [peer.to_hex()])
            .map_err(internal)?;
        Ok(ResponseBody::Accepted)
    }

    pub fn block(&self, peer: UserId, blocked: bool) -> Result<ResponseBody, Error> {
        let conn = self.storage.lock();
        if blocked {
            conn.execute(
                "INSERT INTO blocks(user_id, created_ms) VALUES(?1, ?2) ON CONFLICT DO NOTHING",
                rusqlite::params![peer.to_hex(), common::now_utc_ms()],
            )
            .map_err(internal)?;
            conn.execute("DELETE FROM friends WHERE user_id = ?1", [peer.to_hex()])
                .map_err(internal)?;
        } else {
            conn.execute("DELETE FROM blocks WHERE user_id = ?1", [peer.to_hex()])
                .map_err(internal)?;
        }
        Ok(ResponseBody::Accepted)
    }

    pub fn incoming_friend_requests(&self) -> Vec<ProfileInfo> {
        let conn = self.storage.lock();
        let Ok(mut stmt) = conn.prepare(
            "SELECT user_id,login,avatar_b64 FROM friend_requests r
             WHERE direction IN ('in','both')
             AND NOT EXISTS (SELECT 1 FROM blocks b WHERE b.user_id=r.user_id)
             ORDER BY created_ms DESC",
        ) else {
            return vec![];
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        }) else {
            return vec![];
        };
        rows.filter_map(|row| {
            let (id, login, avatar_b64) = row.ok()?;
            Some(ProfileInfo {
                user_id: UserId::from_hex(&id)?,
                login,
                avatar_b64,
                status: PresenceStatus::Online,
            })
        })
        .collect()
    }

    pub fn friends_list(&self) -> Vec<ProfileInfo> {
        let conn = self.storage.lock();
        let mut stmt = match conn.prepare(
            "SELECT u.user_id, u.login, u.avatar_b64 FROM friends f JOIN users u ON u.user_id = f.user_id",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        stmt.query_map([], |r| {
            Ok(ProfileInfo {
                user_id: UserId::from_hex(&r.get::<_, String>(0)?).unwrap(),
                login: r.get(1)?,
                avatar_b64: r.get(2)?,
                status: PresenceStatus::Online,
            })
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
    }

    // ---------- вложения ----------

    fn attachments_dir(&self, chat_id: ChatId) -> PathBuf {
        self.data_dir
            .join("attachments")
            .join(chat_id.0.to_string())
    }

    #[cfg(test)]
    fn attachment_published(&self, chat_id: ChatId, attachment_id: &str) -> bool {
        let conn = self.storage.lock();
        conn.query_row(
            "SELECT 1 FROM attachments WHERE attachment_id = ?1 AND chat_id = ?2 AND published = 1",
            rusqlite::params![attachment_id, chat_id.0.to_string()],
            |_| Ok(()),
        )
        .is_ok()
    }

    pub fn file_begin(
        &self,
        peer: UserId,
        chat_id: ChatId,
        attachment_id: &str,
        name: &str,
        size: u64,
        sha256_hex: &str,
    ) -> Result<ResponseBody, Error> {
        self.require_member(chat_id, peer)?;
        if size == 0 || size > limits::MAX_ATTACHMENT_BYTES {
            return Err(Error::Invalid("недопустимый размер файла".into()));
        }
        if uuid::Uuid::parse_str(attachment_id).is_err()
            || sha256_hex.len() != 64
            || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::Invalid("идентификатор вложения".into()));
        }
        let safe = sanitize_file_name(name);
        let dir = self.attachments_dir(chat_id);
        std::fs::create_dir_all(&dir).map_err(internal)?;
        let rel = format!("attachments/{}/{}.part", chat_id.0, attachment_id);
        let part = self.data_dir.join(&rel);
        let conn = self.storage.lock();
        conn.execute(
            "INSERT INTO attachments(attachment_id, chat_id, name, size, sha256_hex, rel_path, published, uploader)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
            rusqlite::params![
                attachment_id,
                chat_id.0.to_string(),
                safe,
                size as i64,
                sha256_hex,
                rel, peer.to_hex()
            ],
        )
        .map_err(internal)?;
        match std::fs::File::create_new(&part) {
            Ok(f) => {
                // Файл сразу полного размера: блоки пишутся по смещению в
                // любом порядке (окно передачи), дыры не пройдут SHA-256.
                if let Err(e) = f.set_len(size) {
                    drop(f);
                    let _ = std::fs::remove_file(&part);
                    let _ = conn.execute(
                        "DELETE FROM attachments WHERE attachment_id=?1",
                        [attachment_id],
                    );
                    return Err(internal(e));
                }
            }
            Err(e) => {
                let _ = conn.execute(
                    "DELETE FROM attachments WHERE attachment_id=?1",
                    [attachment_id],
                );
                return Err(internal(e));
            }
        }
        Ok(ResponseBody::FileBegin { accepted: true })
    }

    pub fn file_chunk(
        &self,
        peer: UserId,
        attachment_id: &str,
        offset: u64,
        data_b64: &str,
    ) -> Result<ResponseBody, Error> {
        let (chat_id, size, path) = self.attachment_row(peer, attachment_id)?;
        self.require_member(chat_id, peer)?;
        let data = B64
            .decode(data_b64)
            .map_err(|_| Error::Invalid("base64".into()))?;
        let path = self.data_dir.join(path);
        // Блоки фиксированной сетки: последний короче, остальные ровно
        // FILE_CHUNK_BYTES. Повторная запись того же блока идемпотентна.
        let remaining = match (size as u64).checked_sub(offset) {
            Some(r) if r > 0 => r,
            _ => return Err(Error::Invalid("неверный блок".into())),
        };
        let expect = remaining.min(limits::FILE_CHUNK_BYTES as u64) as usize;
        if !offset.is_multiple_of(limits::FILE_CHUNK_BYTES as u64)
            || data.is_empty()
            || data.len() != expect
        {
            return Err(Error::Invalid("неверный блок".into()));
        }
        use std::io::{Seek, SeekFrom, Write};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(internal)?;
        f.seek(SeekFrom::Start(offset)).map_err(internal)?;
        f.write_all(&data).map_err(internal)?;
        Ok(ResponseBody::FileChunkAck {
            next_offset: offset + data.len() as u64,
        })
    }

    pub fn file_end(&self, peer: UserId, attachment_id: &str) -> Result<ResponseBody, Error> {
        let (chat_id, size, path) = self.attachment_row(peer, attachment_id)?;
        self.require_member(chat_id, peer)?;
        let path = self.data_dir.join(&path);
        let mut file = std::fs::File::open(&path).map_err(internal)?;
        let mut digest = Sha256::new();
        if std::io::copy(&mut file, &mut digest).map_err(internal)? != size as u64 {
            return Err(Error::Invalid("размер не совпадает".into()));
        }
        drop(file);
        let hash = hex::encode(digest.finalize());
        let conn = self.storage.lock();
        let (name, declared): (String, String) = conn
            .query_row(
                "SELECT name, sha256_hex FROM attachments WHERE attachment_id = ?1",
                [attachment_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| Error::NotFound)?;
        if !declared.is_empty() && hash != declared {
            drop(conn);
            let _ = std::fs::remove_file(&path);
            return Err(Error::Invalid("контрольная сумма не совпадает".into()));
        }
        let final_rel = format!("attachments/{}/{}_{}", chat_id.0, attachment_id, name);
        let final_path = self.data_dir.join(&final_rel);
        if self.vault_on() {
            // Вложение на диске — только шифротекст.
            let plain = std::fs::read(&path).map_err(internal)?;
            let sealed = crypto::cache_seal(&self.vault_key, &plain).map_err(internal)?;
            std::fs::write(&final_path, sealed).map_err(internal)?;
            let _ = std::fs::remove_file(&path);
        } else {
            std::fs::rename(&path, &final_path).map_err(internal)?;
        }
        conn.execute(
            "UPDATE attachments SET published = 1, rel_path = ?1 WHERE attachment_id = ?2",
            rusqlite::params![final_rel, attachment_id],
        )
        .map_err(internal)?;
        conn.execute(
            "INSERT INTO attachments_fts(name, attachment_id, chat_id) VALUES(?1, ?2, ?3)",
            rusqlite::params![name, attachment_id, chat_id.0.to_string()],
        )
        .map_err(internal)?;
        Ok(ResponseBody::FilePublished {
            meta: AttachmentMeta {
                attachment_id: attachment_id.to_string(),
                name,
                size: size as u64,
                sha256_hex: hash,
            },
        })
    }

    pub fn file_get(
        &self,
        peer: UserId,
        chat_id: ChatId,
        attachment_id: &str,
        offset: u64,
    ) -> Result<ResponseBody, Error> {
        self.require_member(chat_id, peer)?;
        let conn = self.storage.lock();
        let (path, size): (String, i64) = conn
            .query_row(
                "SELECT rel_path, size FROM attachments
                 WHERE attachment_id = ?1 AND chat_id = ?2 AND published = 1 AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.message_id=attachments.message_id AND m.deleted=1)",
                rusqlite::params![attachment_id, chat_id.0.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| Error::NotFound)?;
        drop(conn);
        let blob = std::fs::read(self.data_dir.join(&path)).map_err(|_| Error::NotFound)?;
        let data = if self.vault_on() {
            // Legacy-вложения могли остаться открытым текстом — читаем как есть.
            crypto::cache_open(&self.vault_key, &blob).unwrap_or(blob)
        } else {
            blob
        };
        let start = (offset as usize).min(data.len());
        let end = (start + limits::FILE_CHUNK_BYTES).min(data.len());
        let buf = data[start..end].to_vec();
        let n = buf.len();
        Ok(ResponseBody::FileData {
            data_b64: B64.encode(&buf),
            total_size: size as u64,
            done: offset + n as u64 >= size as u64,
        })
    }

    fn attachment_row(
        &self,
        peer: UserId,
        attachment_id: &str,
    ) -> Result<(ChatId, i64, String), Error> {
        let conn = self.storage.lock();
        let (cid, size, path): (String, i64, String) = conn
            .query_row(
                "SELECT chat_id, size, rel_path FROM attachments WHERE attachment_id = ?1 AND published=0 AND uploader=?2",
                rusqlite::params![attachment_id, peer.to_hex()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| Error::NotFound)?;
        Ok((
            ChatId(uuid::Uuid::parse_str(&cid).map_err(|_| Error::NotFound)?),
            size,
            path,
        ))
    }

    pub fn confirm_delivery(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        user: UserId,
    ) -> Option<UserId> {
        self.require_member(chat_id, user).ok()?;
        let conn = self.storage.lock();
        let author: String = conn
            .query_row(
                "SELECT author_id FROM messages WHERE message_id=?1 AND chat_id=?2 AND deleted=0",
                rusqlite::params![message_id.0.to_string(), chat_id.to_string()],
                |r| r.get(0),
            )
            .ok()?;
        let id = UserId::from_hex(&author)?;
        if id == user {
            return None;
        }
        conn.execute("INSERT INTO message_delivery(message_id,user_id,delivered_ms) VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",rusqlite::params![message_id.0.to_string(),user.to_hex(),common::now_utc_ms()]).ok()?;
        Some(id)
    }

    pub fn login_of(&self, user: UserId) -> String {
        let conn = self.storage.lock();
        conn.query_row(
            "SELECT login FROM users WHERE user_id = ?1",
            [user.to_hex()],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| user.short())
    }

    /// Единый источник профиля пользователя (логин/аватар/статус) для всех
    /// компонентов интерфейса. Обновляется через remember_profile.
    pub fn profile_of(&self, user: UserId) -> Option<ProfileInfo> {
        let conn = self.storage.lock();
        conn.query_row(
            "SELECT login, avatar_b64, status FROM users WHERE user_id = ?1",
            [user.to_hex()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .ok()
        .map(|(login, avatar_b64, status)| ProfileInfo {
            user_id: user,
            login,
            avatar_b64,
            status: match status.as_str() {
                "DoNotDisturb" => PresenceStatus::DoNotDisturb,
                "Invisible" => PresenceStatus::Invisible,
                _ => PresenceStatus::Online,
            },
        })
    }

    /// Чаты, которые хостит этот экземпляр (для предупреждения при выходе).
    pub fn hosted_chats(&self) -> Vec<ChatInfo> {
        let conn = self.storage.lock();
        let ids: Vec<String> = conn
            .prepare("SELECT chat_id FROM chats")
            .and_then(|mut s| {
                s.query_map([], |r| r.get(0))
                    .map(|it| it.filter_map(|x| x.ok()).collect())
            })
            .unwrap_or_default();
        ids.into_iter()
            .filter_map(|s| uuid::Uuid::parse_str(&s).ok())
            .filter_map(|u| chat_info_conn(&conn, ChatId(u), self.self_id).ok())
            .collect()
    }
}

fn internal(e: impl std::fmt::Display) -> Error {
    Error::Internal(e.to_string())
}

pub fn sanitize_file_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .trim()
        .to_string();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .take(120)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".to_string()
    } else {
        cleaned
    }
}

/// Экранирование пользовательского запроса для FTS5: каждый токен — фразовый
/// префикс в кавычках; служебные символы FTS не проходят.
pub fn sanitize_fts(query: &str) -> String {
    query
        .split_whitespace()
        .take(8)
        .map(|t| {
            let cleaned: String = t.chars().filter(|c| c.is_alphanumeric()).collect();
            if cleaned.is_empty() {
                String::new()
            } else {
                format!("\"{cleaned}\"*")
            }
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn chat_info_conn(
    conn: &rusqlite::Connection,
    chat_id: ChatId,
    host_id: UserId,
) -> Result<ChatInfo, Error> {
    let (creator, owner, name, avatar, version): (String, String, String, String, i64) = conn
        .query_row(
            "SELECT creator_id, owner_id, name, avatar_b64, version FROM chats WHERE chat_id = ?1",
            [chat_id.0.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(|_| Error::NotFound)?;
    let mut stmt = conn
        .prepare(
            "SELECT m.user_id, u.login FROM chat_members m
             LEFT JOIN users u ON u.user_id = m.user_id
             WHERE m.chat_id = ?1 ORDER BY m.joined_ms",
        )
        .map_err(internal)?;
    let members: Vec<MemberInfo> = stmt
        .query_map([chat_id.0.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(internal)?
        .filter_map(|x| x.ok())
        .map(|(uid, login)| {
            let user_id = UserId::from_hex(&uid).unwrap();
            MemberInfo {
                user_id,
                login: login.unwrap_or_else(|| user_id.short()),
                role: if uid == owner {
                    Role::Owner
                } else {
                    Role::Member
                },
            }
        })
        .collect();
    Ok(ChatInfo {
        chat_id,
        creator_id: UserId::from_hex(&creator).ok_or(Error::NotFound)?,
        owner_id: UserId::from_hex(&owner).ok_or(Error::NotFound)?,
        name,
        avatar_b64: avatar,
        version: version as u64,
        members,
        host_user_id: host_id,
        deletions: Vec::new(),
    })
}

fn row_to_message(r: &rusqlite::Row<'_>, chat_id: ChatId) -> rusqlite::Result<Message> {
    let mid: String = r.get(0)?;
    let author: String = r.get(2)?;
    let reply: Option<String> = r.get(5)?;
    Ok(Message {
        message_id: MessageId(uuid::Uuid::parse_str(&mid).unwrap()),
        chat_id,
        seq: r.get(1)?,
        author_id: UserId::from_hex(&author).unwrap(),
        author_login: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
        body_md: r.get(4)?,
        reply_to: reply
            .and_then(|s| uuid::Uuid::parse_str(&s).ok())
            .map(MessageId),
        created_utc_ms: r.get(6)?,
        edited_utc_ms: r.get(7)?,
        attachments: vec![],
    })
}

fn attachments_of(
    conn: &rusqlite::Connection,
    chat_id: ChatId,
    message_id: MessageId,
) -> Vec<AttachmentMeta> {
    let mut stmt = match conn.prepare(
        "SELECT attachment_id, name, size, sha256_hex FROM attachments
         WHERE chat_id = ?1 AND message_id = ?2 AND published = 1",
    ) {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    stmt.query_map(
        rusqlite::params![chat_id.0.to_string(), message_id.0.to_string()],
        |r| {
            Ok(AttachmentMeta {
                attachment_id: r.get(0)?,
                name: r.get(1)?,
                size: r.get::<_, i64>(2)? as u64,
                sha256_hex: r.get(3)?,
            })
        },
    )
    .map(|it| it.filter_map(|x| x.ok()).collect())
    .unwrap_or_default()
}

/// Клиентские ссылки на чужие чаты (без истории).
pub mod client_refs {
    use super::*;

    pub fn upsert_ref(storage: &Storage, chat_id: ChatId, host: UserId, addr: &str) -> Result<()> {
        let conn = storage.lock();
        conn.execute(
            "INSERT INTO chat_refs(chat_id, host_user_id, host_addr) VALUES(?1, ?2, ?3)
             ON CONFLICT(chat_id) DO UPDATE SET host_user_id = excluded.host_user_id,
               host_addr = CASE WHEN excluded.host_addr != '' THEN excluded.host_addr ELSE chat_refs.host_addr END",
            rusqlite::params![chat_id.0.to_string(), host.to_hex(), addr],
        )?;
        Ok(())
    }

    pub fn remove_ref(storage: &Storage, chat_id: ChatId) -> Result<()> {
        let conn = storage.lock();
        conn.execute(
            "DELETE FROM chat_refs WHERE chat_id = ?1",
            [chat_id.0.to_string()],
        )?;
        Ok(())
    }

    pub fn refs(storage: &Storage) -> Vec<(ChatId, UserId, String)> {
        let conn = storage.lock();
        let mut stmt = match conn
            .prepare("SELECT chat_id, host_user_id, host_addr FROM chat_refs ORDER BY order_idx")
        {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        stmt.query_map([], |r| {
            Ok((
                ChatId(uuid::Uuid::parse_str(&r.get::<_, String>(0)?).unwrap()),
                UserId::from_hex(&r.get::<_, String>(1)?).unwrap(),
                r.get::<_, String>(2)?,
            ))
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
    }

    pub fn set_last_read(storage: &Storage, chat_id: ChatId, seq: i64) -> Result<()> {
        let conn = storage.lock();
        conn.execute(
            "UPDATE chat_refs SET last_read_seq = ?1 WHERE chat_id = ?2",
            rusqlite::params![seq, chat_id.0.to_string()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
