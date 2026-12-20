use super::*;
use anyhow::{bail, Context};

// ---------- звонки ----------

fn start_engine(c: &mut Core, socket: std::net::UdpSocket) -> Result<()> {
    if let Some(e) = c.engine.take() {
        e.stop();
    }
    let call = c.call.active.as_ref().context("Нет активного созвона")?;
    let port = socket.local_addr()?.port();
    let cfg = EngineConfig {
        input_id: c.settings.input_device.clone(),
        output_id: c.settings.output_device.clone(),
        mode: c.settings.latency_mode(),
        frame_ms: c.settings.frame_ms,
        codec: c.settings.voice_codec(),
        key: call.voice_key,
        ssrc: ssrc_of(c.identity.user_id()),
        voice_port: port,
        bitrate: c.settings.bitrate,
        vad: c.settings.vad,
        vad_threshold: c.settings.vad_sensitivity,
        frame_counter: call.frame_counter.clone(),
        initially_muted: c.settings.ptt || c.call.active.as_ref().is_some_and(|a| a.mic_muted),
        dsp: c.settings.dsp_config(),
    };
    let engine = Engine::start_on_socket(cfg, c.audio_ev_tx.clone(), socket)?;
    c.actual_voice_port = port;
    tracing::info!(udp_port = port, "голосовой сокет открыт");
    engine
        .shared
        .deafened
        .store(call.deafened, std::sync::atomic::Ordering::Relaxed);
    c.engine = Some(engine);
    Ok(())
}

/// Применяет состояние микрофона к движку и рассылает ростер участникам,
/// чтобы другие ПК видели «микрофон выключен».
pub(super) fn apply_mic(c: &mut Core, muted: bool) {
    if let Some(e) = &c.engine {
        e.shared.mic_muted.store(
            muted || c.settings.ptt,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let me = c.identity.user_id();
    let Some(call) = c.call.active.as_ref() else {
        return;
    };
    let chat_id = call.chat_id;
    let session_id = call.session_id.clone();
    let changed = {
        let Some(room) = c.sessions.get_mut(&chat_id) else {
            return;
        };
        if room.session_id != session_id {
            return;
        }
        let Some(p) = room.participants.get_mut(&me) else {
            return;
        };
        if p.mic_muted == muted {
            false
        } else {
            p.mic_muted = muted;
            room.revision += 1;
            true
        }
    };
    if changed {
        if let Some(event) = snapshot(c, chat_id) {
            dispatch_events(
                c,
                vec![OutEvent {
                    to: EventTarget::ChatMembers(chat_id),
                    event,
                }],
            );
        }
    }
}

fn voice_addr(c: &Core, user: UserId, port: u16) -> Option<SocketAddr> {
    c.node
        .peers
        .lock()
        .get(&user)
        .map(|h| SocketAddr::new(h.addr.ip(), port))
        .or_else(|| {
            c.addr_book
                .get(&user)
                .map(|a| SocketAddr::new(a.ip(), port))
        })
}

pub(super) fn add_voice_peer(c: &mut Core, user: UserId, port: u16) {
    if port == 0 || user == c.identity.user_id() {
        return;
    }
    let Some(engine) = &c.engine else { return };
    let bridge = c.node.peers.lock().get(&user).and_then(|p| p.media.clone());
    if let Some(bridge) = bridge {
        if let Ok(addr) = bridge.media_addr(network::overlay::MediaLane::Voice, c.actual_voice_port)
        {
            engine.shared.add_peer(ssrc_of(user), addr);
        }
    } else if let Some(addr) = voice_addr(c, user, port) {
        engine.shared.add_peer(ssrc_of(user), addr);
    } else {
        tracing::warn!(
            ssrc = ssrc_of(user),
            udp_port = port,
            "голосовой UDP: неизвестен IP участника"
        );
    }
}

pub(super) fn is_member(c: &Core, chat: ChatId, user: UserId) -> bool {
    c.chats
        .get(&chat)
        .filter(|v| v.available)
        .and_then(|v| v.info.as_ref())
        .is_some_and(|i| i.members.iter().any(|m| m.user_id == user))
}

impl SessionReg {
    fn roster(&self) -> CallRoster {
        let mut participants = self.participants.values().cloned().collect::<Vec<_>>();
        participants.sort_unstable_by_key(|p| p.profile.user_id);
        CallRoster {
            session_id: self.session_id.clone(),
            revision: self.revision,
            participants,
        }
    }
}
pub(super) fn snapshot(c: &Core, chat_id: ChatId) -> Option<Event> {
    Some(Event::CallParticipants {
        chat_id,
        roster: c.sessions.get(&chat_id)?.roster(),
    })
}

pub(super) fn call_join(
    c: &mut Core,
    peer: UserId,
    chat_id: ChatId,
    expected: Option<String>,
    udp_port: u16,
    tcp_port: u16,
) -> Result<(ResponseBody, Vec<OutEvent>), common::Error> {
    if udp_port == 0 || !c.is_hosting(chat_id) || !is_member(c, chat_id, peer) {
        return Err(common::Error::Forbidden);
    }
    if expected.as_ref().is_some_and(|id| {
        !c.sessions.get(&chat_id).is_some_and(|session| {
            session.session_id == *id && session.participants.contains_key(&peer)
        })
    }) {
        return Err(common::Error::NotFound);
    }
    let self_id = c.identity.user_id();
    let transport = c.node.peers.lock().get(&peer).cloned();
    let (network_key, address) = if peer == self_id {
        (Some(c.identity.public_key().to_bytes()), None)
    } else {
        transport
            .map(|p| {
                (
                    Some(p.public_key),
                    (p.media.is_none() && tcp_port != 0)
                        .then(|| SocketAddr::new(p.addr.ip(), tcp_port)),
                )
            })
            .unwrap_or_default()
    };
    let profile = if peer == self_id {
        c.self_profile()
    } else {
        ProfileInfo {
            user_id: peer,
            login: c.host.login_of(peer),
            avatar_b64: String::new(),
            status: PresenceStatus::Online,
        }
    };
    let session = c.sessions.entry(chat_id).or_insert_with(|| SessionReg {
        session_id: uuid::Uuid::new_v4().to_string(),
        voice_key: crypto::VoiceCipher::random_key(),
        revision: 0,
        participants: HashMap::new(),
    });
    let event_changed = session.participants.get(&peer).is_none_or(|p| {
        p.udp_port != udp_port || p.address != address || p.network_key != network_key
    });
    session.participants.insert(
        peer,
        CallParticipant {
            profile,
            network_key,
            address,
            udp_port,
            mic_muted: false,
            speaking: false,
        },
    );
    if event_changed {
        session.revision += 1;
    }
    let roster = session.roster();
    let events = if event_changed {
        vec![OutEvent {
            to: EventTarget::ChatMembers(chat_id),
            event: Event::CallParticipants {
                chat_id,
                roster: roster.clone(),
            },
        }]
    } else {
        vec![]
    };
    Ok((
        ResponseBody::CallJoined {
            voice_key: session.voice_key,
            roster,
        },
        events,
    ))
}

pub(super) fn call_leave(c: &mut Core, peer: UserId, chat_id: ChatId, session_id: &str) {
    let Some(room) = c
        .sessions
        .get_mut(&chat_id)
        .filter(|r| r.session_id == session_id)
    else {
        return;
    };
    if room.participants.remove(&peer).is_none() {
        return;
    }
    room.revision += 1;
    let event = if room.participants.is_empty() {
        c.sessions.remove(&chat_id);
        Event::CallEnded {
            chat_id,
            session_id: session_id.into(),
        }
    } else {
        snapshot(c, chat_id).unwrap()
    };
    dispatch_events(
        c,
        vec![OutEvent {
            to: EventTarget::ChatMembers(chat_id),
            event,
        }],
    );
}

pub(super) fn prune_calls(c: &mut Core, disconnected: Option<UserId>) {
    let mut removed = Vec::new();
    for (&chat_id, session) in &c.sessions {
        let members = c.host.chat_info(chat_id);
        for &peer in session.participants.keys() {
            if disconnected == Some(peer)
                || !members
                    .as_ref()
                    .is_ok_and(|m| m.members.iter().any(|p| p.user_id == peer))
            {
                removed.push((chat_id, session.session_id.clone(), peer));
            }
        }
    }
    for (chat, id, peer) in removed {
        call_leave(c, peer, chat, &id);
    }
}

fn ensure_voice_routes(c: &mut Core) {
    let Some(call) = c.call.active.as_ref() else {
        return;
    };
    let participants = call.participants.clone();
    let me = c.identity.user_id();
    for peer in participants.into_iter().filter(|p| p.profile.user_id != me) {
        let id = peer.profile.user_id;
        if c.node.is_connected(id) {
            add_voice_peer(c, id, peer.udp_port);
            continue;
        }
        // A single initiator for each pair also avoids racing two overlay handshakes.
        if me > id {
            continue;
        }
        let key = peer
            .network_key
            .filter(|key| crypto::user_id_from_public_key(key) == id);
        let node = c.node.clone();
        tokio::spawn(async move {
            if let Some(addr) = peer.address {
                if matches!(tokio::time::timeout(std::time::Duration::from_secs(2),node.connect(addr)).await, Ok(Ok(actual)) if actual==id)
                {
                    return;
                }
            }
            if let Some(key) = key {
                let _ = node.connect_overlay(key).await;
            }
        });
    }
}

pub(super) fn apply_roster(c: &mut Core, chat_id: ChatId, roster: CallRoster) {
    if c.call_rooms.get(&chat_id).is_some_and(|cached| {
        cached.session_id == roster.session_id && cached.revision > roster.revision
    }) {
        return;
    }
    let me = c.identity.user_id();
    if let Some(call) = c
        .call
        .active
        .as_ref()
        .filter(|a| a.chat_id == chat_id && a.session_id == roster.session_id)
    {
        if !roster.participants.iter().any(|p| p.profile.user_id == me) {
            stop_local(c);
        } else {
            if let Some(engine) = &c.engine {
                for p in &call.participants {
                    let id = p.profile.user_id;
                    if id != me && !roster.participants.iter().any(|p| p.profile.user_id == id) {
                        engine.shared.remove_peer(ssrc_of(id));
                        detach_voice(c, id);
                    }
                }
            }
            c.call
                .update_participants(&roster.session_id, roster.participants.clone());
            ensure_voice_routes(c);
        }
    }
    c.call_rooms.insert(chat_id, roster);
}

pub(super) fn decode_key(b64: &str) -> Option<[u8; 32]> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .ok()
        .and_then(|v| <[u8; 32]>::try_from(v).ok())
        .filter(|key| *key != [0; 32])
}

fn detach_voice(c: &Core, peer: UserId) {
    if let Some(bridge) = c.node.peers.lock().get(&peer).and_then(|p| p.media.clone()) {
        bridge.detach(network::overlay::MediaLane::Voice);
    }
}

pub(super) fn stop_local(c: &mut Core) {
    if !c.desktop.standalone && c.pending_screen.as_ref().is_none_or(|p| p.mode.is_none()) {
        super::screen_session::stop_all(c);
    }
    if let Some(call) = c.call.end() {
        for p in &call.participants {
            if p.profile.user_id != c.identity.user_id() {
                detach_voice(c, p.profile.user_id);
            }
        }
    }
    if let Some(engine) = c.engine.take() {
        engine.stop();
    }
}

pub(super) fn end_call(c: &mut Core) {
    let active = c.call.active.clone();
    stop_local(c);
    c.joining_call = None;
    if let Some(call) = active {
        leave_room(c, call.coordinator, call.chat_id, call.session_id);
    }
}

fn leave_room(c: &mut Core, host: UserId, chat_id: ChatId, session_id: String) {
    if host == c.identity.user_id() {
        call_leave(c, host, chat_id, &session_id);
    } else {
        let node = c.node.clone();
        tokio::spawn(async move {
            let _ = node
                .request(
                    host,
                    Request::CallLeave {
                        chat_id,
                        session_id,
                    },
                    std::time::Duration::from_secs(4),
                )
                .await;
        });
    }
}

pub(super) async fn join_chat_call(core: &Arc<Mutex<Core>>, chat_id: ChatId, switch: bool) {
    {
        let mut c = core.lock();
        if c.joining_call.is_some() || c.call.in_chat(chat_id) {
            return;
        }
        if c.call.active.is_some() && !switch {
            c.second_call_dialog = Some(chat_id);
            c.repaint();
            return;
        }
        if switch {
            end_call(&mut c);
            c.second_call_dialog = None;
        }
        c.joining_call = Some(chat_id);
        c.repaint();
    }
    let result = join(core, chat_id, false).await;
    let mut c = core.lock();
    if c.joining_call == Some(chat_id) {
        c.joining_call = None;
    }
    if let Err(error) = result {
        c.toast(
            format!("Не удалось войти в созвон: {error:#}"),
            ToastKind::Error,
        );
    }
    c.repaint();
}

pub(super) async fn restart_audio(core: &Arc<Mutex<Core>>) {
    let (chat_id, session_id) = {
        let mut c = core.lock();
        if c.joining_call.is_some() {
            return;
        }
        let Some(call) = &c.call.active else {
            return;
        };
        let identity = (call.chat_id, call.session_id.clone());
        c.joining_call = Some(identity.0);
        identity
    };
    let result = join(core, chat_id, true).await;
    let mut c = core.lock();
    if c.joining_call == Some(chat_id) {
        c.joining_call = None;
    }
    if let Err(error) = result {
        if c.call
            .active
            .as_ref()
            .is_some_and(|a| a.session_id == session_id)
        {
            end_call(&mut c);
        }
        c.toast(
            format!("Не удалось перезапустить звук: {error:#}"),
            ToastKind::Error,
        );
    }
    c.repaint();
}

async fn join(core: &Arc<Mutex<Core>>, chat_id: ChatId, restart: bool) -> Result<()> {
    let (node, host, req, socket) = {
        let mut c = core.lock();
        let host = c
            .chats
            .get(&chat_id)
            .filter(|v| v.available)
            .context("Хост чата недоступен")?
            .host;
        let expected_session = if restart {
            let call = c
                .call
                .active
                .as_ref()
                .filter(|a| a.chat_id == chat_id)
                .context("Созвон уже завершён")?;
            let sid = call.session_id.clone();
            if let Some(engine) = c.engine.take() {
                engine.stop();
            }
            Some(sid)
        } else {
            None
        };
        let socket = audio::bind_voice_socket(c.settings.voice_port)
            .context("Не удалось открыть порт голоса")?;
        let req = Request::CallJoin {
            chat_id,
            expected_session,
            udp_port: socket.local_addr()?.port(),
            tcp_port: c.actual_tcp_port,
        };
        (c.node.clone(), host, req, socket)
    };
    let response = if host == node.self_id {
        let mut c = core.lock();
        let (body, events) = process_request(&mut c, host, req)?;
        dispatch_events(&mut c, events);
        body
    } else {
        node.request(host, req, std::time::Duration::from_secs(5))
            .await?
    };
    let ResponseBody::CallJoined { voice_key, roster } = response else {
        bail!("Хост не подтвердил вход в созвон")
    };
    let session_id = roster.session_id.clone();
    let mut c = core.lock();
    let allowed = if restart {
        c.call
            .active
            .as_ref()
            .is_some_and(|a| a.session_id == session_id)
    } else {
        c.joining_call == Some(chat_id) && c.call.active.is_none()
    };
    if !allowed || !c.chats.get(&chat_id).is_some_and(|v| v.available) {
        leave_room(&mut c, host, chat_id, session_id);
        return Ok(());
    }
    if !restart {
        let name = c.chats[&chat_id].name();
        let profile = c.self_profile();
        c.call.begin(
            session_id.clone(),
            chat_id,
            name,
            voice_key,
            socket.local_addr()?.port(),
            profile,
        )?;
        c.call.active.as_mut().unwrap().coordinator = host;
        // Пред-звонковое состояние микрофона переносится в созвон.
        let pre = c.settings.mic_muted;
        c.call.active.as_mut().unwrap().mic_muted = pre;
    }
    if let Err(error) = start_engine(&mut c, socket) {
        end_call(&mut c);
        return Err(error);
    }
    let pre = c.settings.mic_muted;
    apply_mic(&mut c, pre);
    let roster = c
        .call_rooms
        .get(&chat_id)
        .filter(|cached| {
            cached.session_id == roster.session_id && cached.revision > roster.revision
        })
        .cloned()
        .unwrap_or(roster);
    apply_roster(&mut c, chat_id, roster);
    c.call.mark_active();
    c.audio_restarts = 0;
    c.open_tab(chat_id);
    c.repaint();
    Ok(())
}
