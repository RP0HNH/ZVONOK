use super::*;

/// Шифрует и сохраняет сообщения в локальный кэш клиента (только этот ПК
/// может расшифровать). Вызывается после получения истории/новых сообщений.
pub(super) fn cache_store(c: &Core, chat_id: ChatId, msgs: &[Message]) {
    let key = c.identity.cache_key();
    let items: Vec<(i64, String, Vec<u8>)> = msgs
        .iter()
        .filter_map(|m| {
            if c.chats
                .get(&chat_id)
                .is_some_and(|v| v.deleted.contains(&m.message_id))
            {
                return None;
            }
            let json = serde_json::to_vec(m).ok()?;
            let blob = crypto::cache_seal(&key, &json).ok()?;
            Some((m.seq, m.message_id.0.to_string(), blob))
        })
        .collect();
    if !items.is_empty() {
        let _ = c.storage.cache_put(&chat_id.0.to_string(), &items);
    }
}

/// Читает локальный зашифрованный кэш, когда хост недоступен.
pub(super) fn cache_load(c: &Core, chat_id: ChatId) -> Vec<Message> {
    let key = c.identity.cache_key();
    c.storage
        .cache_load(&chat_id.0.to_string())
        .into_iter()
        .filter_map(|(_, _, blob)| {
            let pt = crypto::cache_open(&key, &blob).ok()?;
            serde_json::from_slice(&pt).ok()
        })
        .collect()
}

pub(super) fn load_history_async(core: &Arc<Mutex<Core>>, chat_id: ChatId, before: Option<i64>) {
    let (host, available, self_id, node) = {
        let c = core.lock();
        let Some(v) = c.chats.get(&chat_id) else {
            return;
        };
        if v.loading {
            return;
        }
        (v.host, v.available, c.identity.user_id(), c.node.clone())
    };
    if host == self_id {
        let mut c = core.lock();
        let mut msgs = None;
        if let Ok(ResponseBody::History { messages, has_more }) =
            c.host
                .history(self_id, chat_id, before, limits::HISTORY_PAGE)
        {
            if let Some(v) = c.chats.get_mut(&chat_id) {
                merge_history(v, messages, has_more, before.is_some());
                msgs = Some(v.messages.clone());
            }
        }
        if let Some(msgs) = msgs {
            cache_store(&c, chat_id, &msgs);
        }
        c.repaint();
        return;
    }
    if !available {
        // Хост офлайн: показываем локальный зашифрованный кэш переписки.
        let mut c = core.lock();
        let cached = cache_load(&c, chat_id);
        if let Some(v) = c.chats.get_mut(&chat_id) {
            if v.messages.is_empty() && !cached.is_empty() {
                v.messages = Arc::new(cached);
                v.has_more = false;
            }
        }
        c.repaint();
        return;
    }
    if let Some(v) = core.lock().chats.get_mut(&chat_id) {
        v.loading = true;
    } else {
        return;
    }
    let core2 = core.clone();
    tokio::spawn(async move {
        let res = node
            .request(
                host,
                Request::History {
                    chat_id,
                    before_seq: before,
                    limit: limits::HISTORY_PAGE,
                },
                std::time::Duration::from_secs(8),
            )
            .await;
        let mut c = core2.lock();
        let mut msgs = None;
        if let Some(v) = c.chats.get_mut(&chat_id) {
            v.loading = false;
            match res {
                Ok(ResponseBody::History { messages, has_more }) => {
                    merge_history(v, messages, has_more, before.is_some());
                    v.available = true;
                    msgs = Some(v.messages.clone());
                }
                Ok(_) => {}
                Err(_) => v.available = false,
            }
        }
        if let Some(msgs) = msgs {
            cache_store(&c, chat_id, &msgs);
        }
        c.repaint();
    });
}

fn merge_history(v: &mut ChatView, messages: Vec<Message>, has_more: bool, prepend: bool) {
    let history = Arc::make_mut(&mut v.messages);
    let mut positions: HashMap<_, _> = history
        .iter()
        .enumerate()
        .map(|(i, m)| (m.message_id, i))
        .collect();
    let older = history.first().map(|m| m.seq);
    let first = messages.first().map(|m| m.seq);
    for m in messages {
        if v.deleted.contains(&m.message_id) {
            continue;
        }
        if let Some(&i) = positions.get(&m.message_id) {
            history[i] = m;
        } else {
            positions.insert(m.message_id, history.len());
            history.push(m);
        }
    }
    history.sort_by_key(|m| m.seq);
    if !prepend && older.is_some() && older < first {
        return;
    }
    v.has_more = has_more;
}

/// Отправка сообщения (локальный хост или удалённый с идемпотентным повтором).
pub(super) fn submit_message(
    core: &Arc<Mutex<Core>>,
    chat_id: ChatId,
    body: String,
    reply_to: Option<MessageId>,
    attachments: Vec<AttachmentMeta>,
) {
    let mut c = core.lock();
    let op_id = OpId::new();
    let message_id = MessageId::new();
    let self_id = c.identity.user_id();
    let hosting = c.is_hosting(chat_id);
    let req = Request::SendMessage {
        op_id,
        chat_id,
        message_id,
        body_md: body.clone(),
        reply_to,
        attachments: attachments.clone(),
    };
    if hosting {
        match c.host.send_message(
            self_id,
            op_id,
            chat_id,
            message_id,
            body.clone(),
            reply_to,
            attachments.clone(),
        ) {
            Ok((ResponseBody::MessageSaved { message }, events)) => {
                if let Some(v) = c.chats.get_mut(&chat_id) {
                    Arc::make_mut(&mut v.messages).push(message);
                    Arc::make_mut(&mut v.statuses).insert(message_id, MsgStatus::Saved);
                    if attachments.is_empty() && v.draft == body {
                        v.draft.clear();
                        v.reply_to = None;
                    }
                }
                dispatch_events(&mut c, events);
            }
            Ok(_) => {}
            Err(e) => c.toast(format!("Ошибка отправки: {e}"), ToastKind::Error),
        }
    } else {
        let host = c.chats.get(&chat_id).map(|v| v.host).unwrap_or(self_id);
        let avail = c.chats.get(&chat_id).map(|v| v.available).unwrap_or(false);
        let login = c.settings.login.clone();
        if let Some(v) = c.chats.get_mut(&chat_id) {
            let now = common::now_utc_ms();
            Arc::make_mut(&mut v.messages).push(Message {
                message_id,
                chat_id,
                seq: i64::MAX,
                author_id: self_id,
                author_login: login,
                body_md: body.clone(),
                reply_to,
                created_utc_ms: now,
                edited_utc_ms: None,
                attachments: attachments.clone(),
            });
            Arc::make_mut(&mut v.statuses).insert(
                message_id,
                if avail {
                    MsgStatus::Sending
                } else {
                    MsgStatus::Failed("хост недоступен".into())
                },
            );
            if attachments.is_empty() && v.draft == body {
                v.draft.clear();
                v.reply_to = None;
            }
            v.pending.push(PendingOp {
                op_id,
                label: "сообщение".into(),
                request: req.clone(),
                host,
            });
        }
        if avail {
            let node = c.node.clone();
            let core2 = core.clone();
            tokio::spawn(async move {
                let res = node
                    .request(host, req, std::time::Duration::from_secs(8))
                    .await;
                let mut c = core2.lock();
                match res {
                    Ok(ResponseBody::MessageSaved { message }) => {
                        if let Some(v) = c.chats.get_mut(&chat_id) {
                            if message.message_id != message_id || message.chat_id != chat_id {
                                return;
                            }
                            v.pending.retain(|p| p.op_id != op_id);
                            if let Some(m) = Arc::make_mut(&mut v.messages)
                                .iter_mut()
                                .find(|m| m.message_id == message_id)
                            {
                                *m = message.clone();
                            }
                            let status = Arc::make_mut(&mut v.statuses);
                            if !matches!(status.get(&message_id), Some(MsgStatus::Delivered)) {
                                status.insert(message_id, MsgStatus::Saved);
                            }
                        }
                        cache_store(&c, chat_id, &[message]);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if let Some(v) = c.chats.get_mut(&chat_id) {
                            Arc::make_mut(&mut v.statuses)
                                .insert(message_id, MsgStatus::Failed(e.to_string()));
                        }
                    }
                }
                c.repaint();
            });
        }
    }
    c.repaint();
}
