use super::*;

pub(super) fn dispatch_events(c: &mut Core, events: Vec<OutEvent>) {
    let membership_changed = events.iter().any(|e| {
        matches!(
            e.event,
            Event::ChatUpdated { .. } | Event::Kicked { .. } | Event::ChatDeleted { .. }
        )
    });
    let self_id = c.identity.user_id();
    for oe in events {
        match oe.to {
            EventTarget::User(u) => {
                if u == self_id {
                    apply_event(c, self_id, oe.event);
                } else {
                    c.node.send_event(u, &oe.event);
                }
            }
            EventTarget::ChatMembers(cid) => {
                let members: Vec<UserId> = c
                    .host
                    .chat_info(cid)
                    .map(|i| i.members.iter().map(|m| m.user_id).collect())
                    .unwrap_or_default();
                for m in members {
                    if m == self_id {
                        apply_event(c, self_id, oe.event.clone());
                    } else {
                        c.node.send_event(m, &oe.event);
                    }
                }
            }
            EventTarget::Local => apply_event(c, self_id, oe.event),
        }
    }
    if membership_changed && !c.sessions.is_empty() {
        voice::prune_calls(c, None);
    }
}

pub(super) async fn handle_request(core: &Arc<Mutex<Core>>, req: IncomingRequest) {
    let peer = req.peer;
    let env = req.envelope;
    if let Request::ScreenClipboard {
        session_id,
        transfer,
        op,
    } = env.request
    {
        clipboard::incoming(core, peer, session_id, transfer, op, req.reply);
        return;
    }
    if let Request::DesktopRequest { id, mode, password } = env.request {
        let core = core.clone();
        tokio::spawn(async move {
            let result = desktop::receive(&core, peer, id, mode, password).await;
            let _ = req.reply.send(result.map_err(messaging::err_response));
        });
        return;
    }
    if let Request::FileEnd { attachment_id } = env.request {
        let host = core.lock().host.clone();
        tokio::task::spawn_blocking(move || {
            let result = if host.is_blocked(peer) {
                Err(common::Error::Forbidden)
            } else {
                host.file_end(peer, &attachment_id)
            };
            let _ = req.reply.send(result.map_err(messaging::err_response));
        });
        return;
    }
    let result = {
        let mut c = core.lock();
        // An incoming TCP socket's source port is ephemeral, not a listen port.
        process_request(&mut c, peer, env.request).map(|(body, events)| {
            let invalidate = !events.is_empty() || !matches!(body, ResponseBody::Pong { .. });
            dispatch_events(&mut c, events);
            if invalidate {
                c.repaint();
            }
            body
        })
    };
    let _ = req.reply.send(result.map_err(messaging::err_response));
}

pub(super) fn process_request(
    c: &mut Core,
    peer: UserId,
    request: Request,
) -> Result<(ResponseBody, Vec<OutEvent>), common::Error> {
    use common::Error;
    let h = &c.host;
    if peer != c.identity.user_id() && h.is_blocked(peer) {
        return Err(Error::Forbidden);
    }
    match request {
        Request::Hello {
            relay,
            protocol_version,
            profile,
            ..
        } => {
            if profile.user_id != peer || profile.login.chars().count() > limits::MAX_LOGIN_CHARS {
                return Err(Error::Forbidden);
            }
            if protocol_version != common::PROTOCOL_VERSION {
                return Err(Error::Invalid(format!(
                    "несовместимая версия протокола: {protocol_version} (ожидается {})",
                    common::PROTOCOL_VERSION
                )));
            }
            c.node.note_hello(peer, relay);
            h.remember_profile(&profile)
                .map_err(|e| Error::Internal(e.to_string()))?;
            if let Some(f) = c.friends.iter_mut().find(|f| f.profile.user_id == peer) {
                f.profile = profile;
                f.online = true;
            }
            let mut events = vec![];
            if c.friends.iter().any(|f| f.profile.user_id == peer) {
                events.push(OutEvent {
                    to: EventTarget::User(peer),
                    event: Event::FriendAccepted {
                        profile: c.self_profile(),
                    },
                });
            }
            for (chat, token) in h.pending_invites_for(peer) {
                events.push(OutEvent {
                    to: EventTarget::User(peer),
                    event: Event::ChatInvite { chat, token },
                });
            }
            events.extend(
                c.sessions
                    .keys()
                    .filter(|&&id| voice::is_member(c, id, peer))
                    .filter_map(|&id| voice::snapshot(c, id))
                    .map(|event| OutEvent {
                        to: EventTarget::User(peer),
                        event,
                    }),
            );
            if c.friends.iter().any(|f| f.profile.user_id == peer) {
                c.remember_relay(peer, relay);
            }
            Ok((
                ResponseBody::Hello {
                    relay: c.node.home_tag(),
                    protocol_version: common::PROTOCOL_VERSION,
                    profile: c.self_profile(),
                },
                events,
            ))
        }
        Request::AcceptInvite { chat_id, token } => h.accept_invite(peer, chat_id, &token),
        Request::DeclineInvite { chat_id, token } => h.decline_invite(peer, chat_id, &token),
        Request::SendMessage {
            op_id,
            chat_id,
            message_id,
            body_md,
            reply_to,
            attachments,
        } => h.send_message(
            peer,
            op_id,
            chat_id,
            message_id,
            body_md,
            reply_to,
            attachments,
        ),
        Request::EditMessage {
            op_id,
            chat_id,
            message_id,
            body_md,
        } => h.edit_message(peer, op_id, chat_id, message_id, body_md),
        Request::DeleteMessage {
            op_id,
            chat_id,
            message_id,
        } => h.delete_message(peer, op_id, chat_id, message_id),
        Request::History {
            chat_id,
            before_seq,
            limit,
        } => Ok((h.history(peer, chat_id, before_seq, limit)?, vec![])),
        Request::ChatInfo {
            chat_id,
            after_deletion,
        } => {
            let mut info = h.chat_info(chat_id)?;
            if !info.members.iter().any(|m| m.user_id == peer) {
                return Err(Error::Forbidden);
            }
            info.deletions = h.deletions_after(chat_id, after_deletion)?;
            let events = voice::snapshot(c, chat_id)
                .into_iter()
                .map(|event| OutEvent {
                    to: EventTarget::User(peer),
                    event,
                })
                .collect();
            Ok((ResponseBody::Chat(info), events))
        }
        Request::Search { query, chat_id } => Ok((h.search(peer, &query, chat_id)?, vec![])),
        Request::TransferOwner {
            op_id,
            chat_id,
            new_owner,
            expected_version,
        } => h.transfer_owner(peer, op_id, chat_id, new_owner, expected_version),
        Request::Kick {
            op_id,
            chat_id,
            user_id,
        } => h.kick(peer, op_id, chat_id, user_id),
        Request::LeaveChat { chat_id } => h.leave_chat(peer, chat_id),
        Request::DeleteChat {
            op_id,
            chat_id,
            confirm_name,
        } => h.delete_chat(peer, op_id, chat_id, &confirm_name),
        Request::RenameChat {
            op_id,
            chat_id,
            name,
        } => h.rename_chat(peer, op_id, chat_id, name),
        Request::InviteToChat { chat_id, user_id } => h.invite_to_chat(peer, chat_id, user_id),
        Request::VirtualNetwork { id, action } => {
            virtual_net::receive(c, peer, id, action)?;
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::FriendRequest { profile } => h.friend_request(peer, profile),
        Request::FriendResponse { .. } | Request::Block { .. } => Err(Error::Forbidden),
        Request::FriendRemove => {
            c.friends.retain(|f| f.profile.user_id != peer);
            let result = h.friend_remove(peer)?;
            virtual_net::forget(c, peer);
            screen_session::disconnect(c, peer);
            Ok((result, vec![]))
        }

        Request::FileBegin {
            chat_id,
            attachment_id,
            name,
            size,
            sha256_hex,
        } => Ok((
            h.file_begin(peer, chat_id, &attachment_id, &name, size, &sha256_hex)?,
            vec![],
        )),
        Request::FileChunk {
            attachment_id,
            offset,
            data_b64,
        } => Ok((
            h.file_chunk(peer, &attachment_id, offset, &data_b64)?,
            vec![],
        )),
        Request::FileEnd { attachment_id } => Ok((h.file_end(peer, &attachment_id)?, vec![])),
        Request::FileGet {
            chat_id,
            attachment_id,
            offset,
        } => Ok((h.file_get(peer, chat_id, &attachment_id, offset)?, vec![])),
        Request::GetProfile => Ok((
            ResponseBody::Profile {
                profile: c.self_profile(),
            },
            vec![],
        )),
        Request::Ping => Ok((
            ResponseBody::Pong {
                host_time_utc_ms: common::now_utc_ms(),
            },
            vec![],
        )),
        Request::CallJoin {
            chat_id,
            expected_session,
            udp_port,
            tcp_port,
        } => voice::call_join(c, peer, chat_id, expected_session, udp_port, tcp_port),
        Request::CallLeave {
            chat_id,
            session_id,
        } => {
            voice::call_leave(c, peer, chat_id, &session_id);
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::ScreenClipboard { .. } | Request::DesktopRequest { .. } => Err(Error::Forbidden),
        Request::DesktopCancel { id } => {
            desktop::cancelled(c, peer, &id);
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::AskControl { session_id } => {
            desktop::ask_received(c, peer, session_id)?;
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::ScreenOffer { .. } => {
            screen_session::offer_received(c, peer, request)?;
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::ScreenAnswer {
            sound,
            hevc,
            session_id,
            accept,
            udp_port,
        } => {
            screen_session::answer_received(c, peer, &session_id, accept, udp_port, hevc, sound);
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::ScreenStop { session_id } => {
            screen_session::stop_received(c, peer, &session_id);
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::ScreenControl {
            motion,
            session_id,
            allow,
            mouse_only,
        } => {
            screen_session::control_received(c, peer, &session_id, allow, mouse_only)?;
            if let Some(route) = c.node.route(peer) {
                route.enable_motion(motion && allow);
            }
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::ScreenInput { session_id, events } => {
            screen_session::input_received(c, peer, &session_id, &events)?;
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::ScreenKeyframe { session_id } => {
            screen_session::keyframe_received(c, peer, &session_id)?;
            Ok((ResponseBody::Accepted, vec![]))
        }
        Request::CreateChat { .. } => Err(Error::Forbidden),
    }
}

// ---------- события ----------

pub(super) fn apply_event(c: &mut Core, from: UserId, ev: Event) {
    let self_id = c.identity.user_id();
    if from != self_id {
        // Only the authenticated recipient can confirm receiving a live message.
        if let Event::DeliveryReceipt {
            chat_id,
            message_id,
            delivered_to,
        } = &ev
        {
            if c.is_hosting(*chat_id) {
                if delivered_to.as_slice() != [from] {
                    return;
                }
                if let Some(author) = c.host.confirm_delivery(*chat_id, *message_id, from) {
                    if author == self_id {
                        apply_event(c, self_id, ev);
                    } else {
                        c.node.send_event(author, &ev);
                    }
                }
                return;
            }
        }
        let from_host = |cid: &ChatId| c.chats.get(cid).is_some_and(|v| v.host == from);
        let allowed = match &ev {
            Event::NewMessage { message } => from_host(&message.chat_id),
            Event::MessageEdited { chat_id, .. }
            | Event::MessageDeleted { chat_id, .. }
            | Event::ChatDeleted { chat_id }
            | Event::Kicked { chat_id }
            | Event::DeliveryReceipt { chat_id, .. } => from_host(chat_id),
            Event::ChatUpdated { chat } => {
                chat.host_user_id == from
                    && from_host(&chat.chat_id)
                    && c.chats[&chat.chat_id]
                        .info
                        .as_ref()
                        .is_none_or(|i| i.version <= chat.version)
            }
            Event::ChatInvite { chat, .. } => {
                chat.host_user_id == from
                    && !c.chats.contains_key(&chat.chat_id)
                    && !c.host.is_blocked(from)
            }
            Event::FriendRequest { .. } => false,
            Event::FriendAccepted { profile } => profile.user_id == from,
            Event::Presence { user_id, .. } => *user_id == from,
            Event::CallParticipants { chat_id, roster } => {
                from_host(chat_id)
                    && !roster.participants.is_empty()
                    && roster.participants.len() <= limits::MAX_MEMBERS
                    && roster.participants.iter().all(|p| p.udp_port != 0)
            }
            Event::CallEnded { chat_id, .. } => from_host(chat_id),
            Event::HostShuttingDown { chat_ids } => chat_ids.iter().any(from_host),
            Event::ScreenStopped { session_id } => {
                c.screen_host.as_ref().is_some_and(|h| {
                    h.session_id == *session_id && h.viewers.iter().any(|v| v.peer == from)
                }) || c
                    .screen_view
                    .as_ref()
                    .is_some_and(|v| v.peer == from && v.session_id == *session_id)
            }
        };
        if !allowed {
            return;
        }
    }
    match ev {
        Event::NewMessage { message } => {
            let cid = message.chat_id;
            let active = c.active == Some(cid);
            if c.chats
                .get(&cid)
                .is_some_and(|v| v.deleted.contains(&message.message_id))
            {
                return;
            }
            let cached_msg = message.clone();
            if let Some(v) = c.chats.get_mut(&cid) {
                if from != self_id && message.author_id != self_id {
                    c.node.send_event(
                        from,
                        &Event::DeliveryReceipt {
                            chat_id: cid,
                            message_id: message.message_id,
                            delivered_to: vec![self_id],
                        },
                    );
                }
                if !v
                    .messages
                    .iter()
                    .any(|m| m.message_id == message.message_id)
                {
                    let author = message.author_id;
                    Arc::make_mut(&mut v.messages).push(message);
                    if !active && author != self_id {
                        v.unread += 1;
                    }
                } else {
                    Arc::make_mut(&mut v.statuses)
                        .entry(message.message_id)
                        .or_insert(MsgStatus::Saved);
                }
            }
            history::cache_store(c, cid, &[cached_msg]);
        }
        Event::MessageEdited {
            chat_id,
            message_id,
            body_md,
            edited_utc_ms,
        } => {
            if let Some(v) = c.chats.get_mut(&chat_id) {
                if let Some(m) = Arc::make_mut(&mut v.messages)
                    .iter_mut()
                    .find(|m| m.message_id == message_id)
                {
                    if v.editing == Some(message_id) && v.draft == body_md {
                        v.editing = None;
                        v.draft = std::mem::take(&mut v.saved_draft);
                    }
                    m.body_md = body_md;
                    m.edited_utc_ms = Some(edited_utc_ms);
                }
            }
        }
        Event::MessageDeleted {
            chat_id,
            message_id,
        } => {
            if let Some(v) = c.chats.get_mut(&chat_id) {
                if v.editing == Some(message_id) {
                    v.editing = None;
                    v.draft = std::mem::take(&mut v.saved_draft);
                }
                Arc::make_mut(&mut v.deleted).insert(message_id);
                if v.reply_to == Some(message_id) {
                    v.reply_to = None;
                }
                if v.highlight == Some(message_id) {
                    v.highlight = None;
                }
                Arc::make_mut(&mut v.statuses).remove(&message_id);
                Arc::make_mut(&mut v.messages).retain(|m| m.message_id != message_id);
            }
            c.search
                .hits
                .retain(|hit| hit.message_id != message_id || hit.chat_id != chat_id);
            let _ = c.storage.lock().execute(
                "DELETE FROM client_cache WHERE chat_id=?1 AND message_id=?2",
                [chat_id.to_string(), message_id.0.to_string()],
            );
        }
        Event::ChatUpdated { mut chat } => {
            let cid = chat.chat_id;
            for (revision, message_id) in std::mem::take(&mut chat.deletions) {
                if let Some(v) = c.chats.get_mut(&cid) {
                    v.deletion_cursor = v.deletion_cursor.max(revision);
                    if v.deleted.contains(&message_id) {
                        continue;
                    }
                }
                apply_event(
                    c,
                    from,
                    Event::MessageDeleted {
                        chat_id: cid,
                        message_id,
                    },
                );
            }
            let host = chat.host_user_id;
            let self_id = c.identity.user_id();
            let still_member = chat.members.iter().any(|m| m.user_id == self_id);
            if !still_member && c.call.in_chat(cid) {
                end_call(c);
            }
            let prev_owner = c
                .chats
                .get(&cid)
                .and_then(|v| v.info.as_ref())
                .map(|i| i.owner_id);
            let new_owner = chat.owner_id;
            let revoked = !still_member && host != self_id;
            {
                let v = c
                    .chats
                    .entry(cid)
                    .or_insert_with(|| ChatView::new_ref(host, String::new()));
                v.info = Some(chat);
                v.available = !revoked;
                if revoked {
                    // доступ отозван: содержимое чужого чата скрывается
                    Arc::make_mut(&mut v.messages).clear();
                    v.statuses = Default::default();
                    v.pending.clear();
                }
            }
            if revoked {
                c.close_tab(cid);
                let _ = c.storage.cache_clear(&cid.0.to_string());
            }
            if prev_owner.is_some_and(|o| o != new_owner) {
                if new_owner == self_id {
                    c.toast("Вы теперь владелец чата", ToastKind::Info);
                } else {
                    c.toast("Владелец чата изменён", ToastKind::Info);
                }
            }
        }
        Event::ChatDeleted { chat_id } => {
            if c.call.in_chat(chat_id) {
                end_call(c);
            }
            c.chats.remove(&chat_id);
            c.call_rooms.remove(&chat_id);
            c.close_tab(chat_id);
            let _ = client_refs::remove_ref(&c.storage, chat_id);
            let _ = c.storage.cache_clear(&chat_id.0.to_string());
            c.toast("Чат удалён владельцем", ToastKind::Info);
        }
        Event::Kicked { chat_id } => {
            if c.call.in_chat(chat_id) {
                end_call(c);
            }
            c.chats.remove(&chat_id);
            c.call_rooms.remove(&chat_id);
            c.close_tab(chat_id);
            let _ = client_refs::remove_ref(&c.storage, chat_id);
            let _ = c.storage.cache_clear(&chat_id.0.to_string());
            c.toast("Вы исключены из чата", ToastKind::Error);
        }
        Event::ChatInvite { chat, token } => {
            c.remember_contact_key(chat.host_user_id);
            match c
                .invites
                .iter_mut()
                .find(|(i, _)| i.chat_id == chat.chat_id)
            {
                Some((i, old)) if *old != token => {
                    *i = chat;
                    *old = token;
                    c.persist_invites();
                }
                None => {
                    c.invites.push((chat, token));
                    c.persist_invites();
                }
                _ => {}
            }
        }
        Event::FriendRequest { profile } => {
            c.host.remember_profile(&profile).ok();
            c.remember_contact_key(profile.user_id);
            let relay = c
                .node
                .route(profile.user_id)
                .and_then(|route| route.relay_hint());
            c.remember_relay(profile.user_id, relay);
            c.friend_requests = c.host.incoming_friend_requests();
        }
        Event::FriendAccepted { profile } => {
            if c.host.friend_accepted(from, profile.clone()).is_err() {
                return;
            }
            c.friend_requests.retain(|p| p.user_id != from);
            if !c.friends.iter().any(|f| f.profile.user_id == from) {
                c.friends.push(FriendView {
                    profile,
                    online: true,
                });
            }
            c.toast("Запрос дружбы принят", ToastKind::Info);
        }
        Event::Presence {
            user_id,
            online,
            status,
        } => {
            if let Some(f) = c.friends.iter_mut().find(|f| f.profile.user_id == user_id) {
                f.online = online;
                f.profile.status = status;
            }
        }
        Event::CallParticipants { chat_id, roster } => {
            voice::apply_roster(c, chat_id, roster);
        }
        Event::CallEnded {
            chat_id,
            session_id,
        } => {
            if c.call_rooms
                .get(&chat_id)
                .is_some_and(|roster| roster.session_id == session_id)
            {
                c.call_rooms.remove(&chat_id);
            }
            if c.call
                .active
                .as_ref()
                .is_some_and(|a| a.chat_id == chat_id && a.session_id == session_id)
            {
                voice::stop_local(c);
            }
        }
        Event::DeliveryReceipt {
            chat_id,
            message_id,
            delivered_to,
        } => {
            if let Some(v) = c.chats.get_mut(&chat_id) {
                if !delivered_to.is_empty() {
                    Arc::make_mut(&mut v.statuses).insert(message_id, MsgStatus::Delivered);
                }
            }
        }
        Event::HostShuttingDown { chat_ids } => {
            for cid in chat_ids {
                if let Some(v) = c.chats.get_mut(&cid).filter(|v| v.host == from) {
                    v.available = false;
                }
            }
            c.toast(
                "Хост завершает работу — чаты скоро станут недоступны",
                ToastKind::Error,
            );
        }
        Event::ScreenStopped { session_id } => {
            screen_session::stop_received(c, from, &session_id);
        }
    }
}

pub(super) fn on_disconnect(c: &mut Core, peer: UserId) {
    if c.node.is_connected(peer) {
        return;
    }
    for v in c.chats.values_mut() {
        if v.host == peer {
            v.available = false;
        }
    }
    if let Some(f) = c.friends.iter_mut().find(|f| f.profile.user_id == peer) {
        f.online = false;
    }
    c.call_rooms
        .retain(|cid, _| c.chats.get(cid).is_some_and(|v| v.host != peer));
    if c.call
        .active
        .as_ref()
        .is_some_and(|a| a.coordinator == peer)
    {
        voice::stop_local(c);
        c.toast("Связь с хостом созвона потеряна", ToastKind::Error);
    }
    voice::prune_calls(c, Some(peer));
    screen_session::disconnect(c, peer);
    c.rtt.remove(&peer);
}
