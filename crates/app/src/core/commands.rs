use super::*;

// ---------- команды UI ----------

fn manage_chat(core: &Arc<Mutex<Core>>, cid: ChatId, req: Request) {
    let mut c = core.lock();
    let Some(host) = c.chats.get(&cid).map(|v| v.host) else {
        return;
    };
    let leave = matches!(req, Request::LeaveChat { .. });
    let invite = matches!(req, Request::InviteToChat { .. });
    let finish = move |c: &mut Core, result: Result<()>| {
        match result {
            Err(e) => c.toast(format!("Действие отклонено: {e}"), ToastKind::Error),
            Ok(()) if leave => {
                c.close_tab(cid);
                c.chats.remove(&cid);
                let _ = client_refs::remove_ref(&c.storage, cid);
                let _ = c.storage.cache_clear(&cid.0.to_string());
            }
            Ok(()) if invite => c.toast("Приглашение создано", ToastKind::Info),
            _ => {}
        }
        c.repaint();
    };
    if host == c.identity.user_id() {
        let result = process_request(&mut c, host, req)
            .map(|(_, events)| dispatch_events(&mut c, events))
            .map_err(anyhow::Error::from);
        finish(&mut c, result);
    } else {
        let node = c.node.clone();
        let core = core.clone();
        tokio::spawn(async move {
            let result = node
                .request(host, req, std::time::Duration::from_secs(8))
                .await
                .map(|_| ());
            finish(&mut core.lock(), result);
        });
    }
}

pub(super) async fn handle_cmd(core: &Arc<Mutex<Core>>, cmd: Cmd) {
    match cmd {
        Cmd::Adapter(action) => virtual_net::command(core, action),
        Cmd::Diagnose => {
            let mut c = core.lock();
            c.last_attempt.clear();
            c.next_profile = std::time::Instant::now();
            let check = c.node.clone();
            tokio::spawn(async move {
                check.recheck_network().await;
            });
            let node = c.node.clone();
            for id in node.connected() {
                let n = node.clone();
                tokio::spawn(async move {
                    n.probe(id).await;
                });
            }
            c.toast(
                "Проверяем ответы друзей и доступные маршруты",
                ToastKind::Info,
            );
        }
        Cmd::EnableInternet => {
            enable_internet(core).await;
        }
        Cmd::Connect(ref addr) | Cmd::FriendRequestAddr(ref addr) => {
            connect(core, addr, matches!(cmd, Cmd::FriendRequestAddr(_))).await
        }
        Cmd::CreateChat { name, invitees } => {
            let mut c = core.lock();
            let chat_id = ChatId::new();
            let self_id = c.identity.user_id();
            match c
                .host
                .create_chat(self_id, OpId::new(), chat_id, name, invitees)
            {
                Ok((ResponseBody::Chat(info), events)) => {
                    let v = c
                        .chats
                        .entry(chat_id)
                        .or_insert_with(|| ChatView::new_ref(self_id, String::new()));
                    v.info = Some(info);
                    v.available = true;
                    dispatch_events(&mut c, events);
                    c.open_tab(chat_id);
                    c.create_dialog = false;
                }
                Ok(_) => {}
                Err(e) => c.toast(format!("Не удалось создать чат: {e}"), ToastKind::Error),
            }
            c.repaint();
        }
        Cmd::AcceptInvite { chat_id, token } => respond_to_invite(core, chat_id, token, true).await,
        Cmd::DeclineInvite { chat_id, token } => {
            respond_to_invite(core, chat_id, token, false).await
        }
        Cmd::Send {
            chat_id,
            body,
            reply_to,
            attachments,
        } => {
            submit_message(core, chat_id, body, reply_to, attachments);
            core.lock().repaint();
        }
        Cmd::EditMsg {
            chat_id,
            message_id,
            body,
        } => manage_chat(
            core,
            chat_id,
            Request::EditMessage {
                chat_id,
                message_id,
                op_id: OpId::new(),
                body_md: body,
            },
        ),
        Cmd::DeleteMsg {
            chat_id,
            message_id,
        } => manage_chat(
            core,
            chat_id,
            Request::DeleteMessage {
                chat_id,
                message_id,
                op_id: OpId::new(),
            },
        ),
        Cmd::LoadHistory { chat_id, before } => {
            load_history_async(core, chat_id, before);
            core.lock().repaint();
        }
        Cmd::Search(query) => search(core, query),
        Cmd::TransferOwner {
            chat_id,
            new_owner,
            version,
        } => {
            let mut c = core.lock();
            c.transfer_dialog = None;
            // Берём актуальную версию, чтобы не ловить VersionConflict.
            let current = c
                .chats
                .get(&chat_id)
                .and_then(|v| v.info.as_ref())
                .map(|i| i.version)
                .unwrap_or(version);
            drop(c);
            manage_chat(
                core,
                chat_id,
                Request::TransferOwner {
                    chat_id,
                    op_id: OpId::new(),
                    new_owner,
                    expected_version: current,
                },
            );
        }
        Cmd::Kick { chat_id, user } => manage_chat(
            core,
            chat_id,
            Request::Kick {
                chat_id,
                op_id: OpId::new(),
                user_id: user,
            },
        ),
        Cmd::Leave(chat_id) => manage_chat(core, chat_id, Request::LeaveChat { chat_id }),
        Cmd::DeleteChat { chat_id, name } => {
            core.lock().delete_dialog = None;
            manage_chat(
                core,
                chat_id,
                Request::DeleteChat {
                    chat_id,
                    op_id: OpId::new(),
                    confirm_name: name,
                },
            );
        }
        Cmd::Rename { chat_id, name } => manage_chat(
            core,
            chat_id,
            Request::RenameChat {
                chat_id,
                op_id: OpId::new(),
                name,
            },
        ),
        Cmd::InviteUser { chat_id, user } => manage_chat(
            core,
            chat_id,
            Request::InviteToChat {
                chat_id,
                user_id: user,
            },
        ),
        Cmd::FriendAccept(user) => {
            let mut c = core.lock();
            let profile = c.self_profile();
            let online = c.node.is_connected(user);
            if let Ok((_, events)) = c.host.friend_response(user, true, profile) {
                if let Some(profile) = c
                    .host
                    .friends_list()
                    .into_iter()
                    .find(|p| p.user_id == user)
                {
                    c.friends.retain(|f| f.profile.user_id != user);
                    screen_session::disconnect(&mut c, user);
                    c.friends.push(FriendView { profile, online });
                }
                dispatch_events(&mut c, events);
            }
            c.friend_requests = c.host.incoming_friend_requests();
            c.repaint();
        }
        Cmd::FriendDecline(user) => {
            let mut c = core.lock();
            let _ = c.host.friend_response(user, false, c.self_profile());
            c.friend_requests = c.host.incoming_friend_requests();
            c.repaint();
        }
        Cmd::FriendRemove(user) => {
            let mut c = core.lock();
            virtual_net::forget(&mut c, user);
            let _ = c.host.friend_remove(user);
            c.friends.retain(|f| f.profile.user_id != user);
            screen_session::disconnect(&mut c, user);
            let node = c.node.clone();
            tokio::spawn(async move {
                let _ = node
                    .request(
                        user,
                        Request::FriendRemove,
                        std::time::Duration::from_secs(3),
                    )
                    .await;
            });
            c.repaint();
        }
        Cmd::Block(user, blocked) => {
            let mut c = core.lock();
            let _ = c.host.block(user, blocked);
            if blocked {
                virtual_net::forget(&mut c, user);
                c.friends.retain(|f| f.profile.user_id != user);
                screen_session::disconnect(&mut c, user);
            }
            c.friend_requests = c.host.incoming_friend_requests();
            c.repaint();
        }
        Cmd::StartCall(chat_id) => voice::join_chat_call(core, chat_id, false).await,
        Cmd::SwitchCall(chat_id) => voice::join_chat_call(core, chat_id, true).await,
        Cmd::LeaveCall => {
            let mut c = core.lock();
            end_call(&mut c);
            c.repaint();
        }
        Cmd::DesktopPassword(mode, password) => desktop::set_password(core, mode, password).await,
        Cmd::DesktopConnect(peer, mode, password) => {
            desktop::connect(core, peer, mode, password).await
        }
        Cmd::DesktopDecide(id, mode) => desktop::decide(core, id, mode).await,
        Cmd::DesktopCancel => desktop::cancel(&mut core.lock()),
        Cmd::AskControl => desktop::ask(core).await,
        Cmd::StartScreenCall => screen_session::offer_call(core).await,
        Cmd::AcceptScreen => screen_session::accept(core).await,
        Cmd::DeclineScreen => screen_session::decline(core).await,
        Cmd::StopScreen => screen_session::stop(core).await,
        Cmd::SetScreenControl(allow) => {
            let mut c = core.lock();
            screen_session::set_control(&mut c, allow);
            c.repaint();
        }
        Cmd::InterruptScreenControl => {
            let mut c = core.lock();
            if c.screen_host.is_some() {
                screen_session::set_control(&mut c, false);
                c.toast("Управление прервано: Ctrl+Esc", ToastKind::Info);
            }
            c.repaint();
        }
        Cmd::HotkeyUnavailable => {
            core.lock().toast(
                "Ctrl+Esc занят другим приложением — прервать управление можно кнопкой «Отозвать ввод»",
                ToastKind::Error,
            );
        }
        Cmd::RestartElevated => {
            let elevated = {
                let c = core.lock();
                c.save_settings();
                let _ = c.storage.persist();
                elevate_restart()
            };
            if elevated {
                std::process::exit(0);
            }
            core.lock().toast(
                "Не удалось запросить права администратора",
                ToastKind::Error,
            );
        }
        Cmd::Clipboard {
            session,
            copy,
            sequence,
        } => clipboard::start(core, session, copy, sequence),
        Cmd::SendScreenInput(events) => {
            let mut c = core.lock();
            screen_session::send_input(&mut c, events);
        }
        Cmd::ToggleMic => {
            let mut c = core.lock();
            c.settings.mic_muted = !c.settings.mic_muted;
            let muted = c.settings.mic_muted;
            if let Some(call) = &mut c.call.active {
                call.mic_muted = muted;
            }
            voice::apply_mic(&mut c, muted);
            c.save_settings();
            c.repaint();
        }
        Cmd::ToggleDeafen => {
            let mut c = core.lock();
            let deaf = if let Some(call) = &mut c.call.active {
                call.deafened = !call.deafened;
                Some(call.deafened)
            } else {
                None
            };
            if let (Some(d), Some(e)) = (deaf, &c.engine) {
                e.shared
                    .deafened
                    .store(d, std::sync::atomic::Ordering::Relaxed);
            }
            c.repaint();
        }
        Cmd::PeerVolume { ssrc, volume } => {
            let c = core.lock();
            if let Some(e) = &c.engine {
                e.shared.set_peer_volume(ssrc, volume);
            }
        }
        Cmd::PeerMute { ssrc, muted } => {
            let c = core.lock();
            if let Some(e) = &c.engine {
                e.shared.set_peer_muted(ssrc, muted);
            }
        }
        Cmd::AttachFile { chat_id, path } => {
            upload_file(core.clone(), chat_id, path).await;
        }
        Cmd::Preview {
            chat_id,
            meta,
            player,
        } => {
            transfers::preview(core.clone(), chat_id, meta, player).await;
        }
        Cmd::DownloadFile {
            chat_id,
            meta,
            dest,
        } => {
            download_file(core.clone(), chat_id, meta, dest).await;
        }
        Cmd::MarkRead(cid, seq) => {
            let storage = core.lock().storage.clone();
            let _ = client_refs::set_last_read(&storage, cid, seq);
        }
        Cmd::SaveSettings => {
            let mut c = core.lock();
            c.save_settings();
            broadcast_presence(&mut c);
            let enabled = c.settings.discovery;
            c.discovery_tx.send_if_modified(|value| {
                if *value == enabled {
                    return false;
                }
                *value = enabled;
                true
            });
            if !enabled {
                c.discovered.clear();
            }
            let _ = c.host.remember_profile(&c.self_profile());
            let _ = c
                .profile_tx
                .send((c.settings.login.clone(), c.settings.status.clone()));
            c.repaint();
        }
        Cmd::RestartAudio => voice::restart_audio(core).await,
        Cmd::ExportProfile { passphrase, path } => {
            let identity = core.lock().identity.clone();
            let result = identity.export_encrypted(&passphrase);
            let mut c = core.lock();
            match result {
                Ok(blob) => match std::fs::write(&path, blob) {
                    Ok(_) => c.toast("Профиль экспортирован", ToastKind::Info),
                    Err(e) => c.toast(format!("Ошибка записи: {e}"), ToastKind::Error),
                },
                Err(e) => c.toast(format!("Ошибка экспорта: {e:#}"), ToastKind::Error),
            }
        }
        Cmd::ImportProfile { passphrase, path } => {
            let mut c = core.lock();
            let data = std::fs::read(&path);
            match data {
                Ok(bytes) => match Identity::import_encrypted(&bytes, &passphrase) {
                    Ok(id) => {
                        let dir = c.data_dir.join("profiles");
                        let old = dir.join("identity.toml");
                        let backup =
                            dir.join(format!("identity-backup-{}.toml", common::now_utc_ms()));
                        let _ = std::fs::rename(&old, &backup);
                        match id.save_to(&dir) {
                            Ok(_) => c.toast(
                                "Профиль импортирован. Перезапустите приложение для применения ключей.",
                                ToastKind::Info,
                            ),
                            Err(e) => c.toast(format!("Ошибка записи профиля: {e:#}"), ToastKind::Error),
                        }
                    }
                    Err(e) => c.toast(format!("Импорт отклонён: {e:#}"), ToastKind::Error),
                },
                Err(e) => c.toast(format!("Ошибка чтения: {e}"), ToastKind::Error),
            }
            c.repaint();
        }
        Cmd::BackupDb(path) => {
            let mut c = core.lock();
            match c.storage.backup_to(&path) {
                Ok(_) => c.toast("Резервная копия создана", ToastKind::Info),
                Err(e) => c.toast(format!("Ошибка копии: {e:#}"), ToastKind::Error),
            }
        }
        Cmd::RestoreDb(path) => {
            let mut c = core.lock();
            match c.storage.restore_from(&path) {
                Ok(_) => c.toast(
                    "Данные восстановлены. Перезапустите приложение.",
                    ToastKind::Info,
                ),
                Err(e) => c.toast(format!("Ошибка восстановления: {e:#}"), ToastKind::Error),
            }
        }
        Cmd::StartRecord(chat) => {
            let mut c = core.lock();
            if c.recorder.is_some() {
                return;
            }
            let path = c
                .data_dir
                .join("cache")
                .join(format!("rec-{}.wav", common::now_utc_ms()));
            let _ = std::fs::create_dir_all(c.data_dir.join("cache"));
            match Recorder::start(
                path.clone(),
                c.settings.input_device.clone(),
                c.settings.dsp_config(),
                c.vault_key,
            ) {
                Ok(r) => {
                    c.recorder = Some(r);
                    c.record_started = Some((chat, std::time::Instant::now()));
                }
                Err(e) => c.toast(format!("Запись недоступна: {e:#}"), ToastKind::Error),
            }
            c.repaint();
        }
        Cmd::StopRecord { send_to } => {
            let (recorder, chat) = {
                let mut c = core.lock();
                (
                    c.recorder.take(),
                    c.record_started.take().map(|(chat, _)| chat),
                )
            };
            let Some(r) = recorder else { return };
            let path = tokio::task::spawn_blocking(move || r.stop())
                .await
                .ok()
                .flatten();
            if let Some(path) = path {
                if let Some(id) = send_to.filter(|id| Some(*id) == chat) {
                    // WAV на диске зашифрован: для отправки расшифровываем во
                    // временный файл, который сразу удаляется.
                    let key = core.lock().vault_key;
                    let send_path = if key != [0; 32] {
                        match crypto::cache_open(&key, &std::fs::read(&path).unwrap_or_default()) {
                            Ok(plain) => {
                                let tmp = path.with_extension("send.wav");
                                let _ = std::fs::write(&tmp, plain);
                                tmp
                            }
                            Err(_) => path.clone(),
                        }
                    } else {
                        path.clone()
                    };
                    upload_file(core.clone(), id, send_path.clone()).await;
                    if send_path != path {
                        let _ = tokio::fs::remove_file(send_path).await;
                    }
                }
                let _ = tokio::fs::remove_file(path).await;
            } else {
                core.lock()
                    .toast("Нет звука. Проверьте микрофон", ToastKind::Error);
            }
            core.lock().repaint();
        }
        Cmd::CancelRecord => {
            let mut c = core.lock();
            c.record_started = None;
            if let Some(r) = c.recorder.take() {
                tokio::task::spawn_blocking(move || {
                    if let Some(path) = r.stop() {
                        let _ = std::fs::remove_file(path);
                    }
                });
            }
            c.repaint();
        }
        Cmd::Shutdown => {
            let mut c = core.lock();
            let hosted = c.host.hosted_chats();
            for peer in c.node.connected() {
                c.node.send_event(
                    peer,
                    &Event::HostShuttingDown {
                        chat_ids: hosted
                            .iter()
                            .filter(|chat| chat.members.iter().any(|m| m.user_id == peer))
                            .map(|chat| chat.chat_id)
                            .collect(),
                    },
                );
            }
            end_call(&mut c);
            if let Some(h) = c.screen_host.take() {
                for v in &h.viewers {
                    c.node.send_event(
                        v.peer,
                        &Event::ScreenStopped {
                            session_id: h.session_id.clone(),
                        },
                    );
                }
            }
            if let Some(v) = c.screen_view.take() {
                c.node.send_event(
                    v.peer,
                    &Event::ScreenStopped {
                        session_id: v.session_id.clone(),
                    },
                );
            }
            c.save_settings();
            // process::exit does not run TempDir destructors.
            drop(std::mem::take(&mut c.clipboard));
            std::process::exit(0);
        }
    }
}

async fn enable_internet(core: &Arc<Mutex<Core>>) -> bool {
    let (node, relay, mut relay_only, mut proxy, bypass_tor, two_hop, hop1, direct, stun) = {
        let c = core.lock();
        (
            c.node.clone(),
            c.settings.relay_url.trim().to_owned(),
            c.settings.relay_only,
            c.settings.proxy_url.trim().to_owned(),
            c.settings.bypass_tor,
            c.settings.two_hop,
            c.settings.hop1_url.trim().to_owned(),
            c.settings.direct,
            c.settings.stun_servers.clone(),
        )
    };
    if !stun.trim().is_empty() {
        *node.stun_servers.lock() = stun
            .split(['\n', ';', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if bypass_tor {
        if let Some(p) = crate::bypass::tor_proxy().await {
            proxy = p;
            relay_only = true;
        }
    }
    if two_hop && !hop1.is_empty() {
        proxy = hop1;
        relay_only = true;
    }
    let result = node
        .start_overlay(
            (!relay.is_empty()).then_some(relay.as_str()),
            relay_only,
            (!proxy.is_empty()).then_some(proxy.as_str()),
            direct,
        )
        .await;
    let mut c = core.lock();
    if let Err(e) = result {
        c.toast(
            format!(
                "Не запустилось подключение между сетями. Проверьте настройки ретранслятора. {e}"
            ),
            ToastKind::Error,
        );
        return false;
    }
    if !c.settings.internet {
        c.settings.internet = true;
        c.save_settings();
        c.toast("Подключение между сетями включено", ToastKind::Info);
    }
    c.repaint();
    drop(c);
    tokio::spawn(crate::bypass::auto_fallback(core.clone()));
    true
}

async fn connect(core: &Arc<Mutex<Core>>, addr: &str, add: bool) {
    let addr = addr.trim();
    let (node, profile, dest, sock) = {
        let mut c = core.lock();
        let (known, code) = if addr.starts_with("zv://") {
            match c.resolve_virtual(addr) {
                Ok((id, key)) => (Some(id), key),
                Err(e) => {
                    c.toast(e.to_string(), ToastKind::Error);
                    return;
                }
            }
        } else {
            let code = network::overlay::parse_contact_code(addr);
            (
                code.as_ref()
                    .map(crypto::user_id_from_public_key)
                    .or_else(|| UserId::from_hex(addr)),
                code,
            )
        };
        if let Some(id) = known {
            if id == c.identity.user_id() {
                c.toast(
                    "Это ваш адрес. Вставьте приглашение друга.",
                    ToastKind::Error,
                );
                return;
            }
            if c.host.is_blocked(id) {
                c.toast("Пользователь заблокирован", ToastKind::Error);
                return;
            }
        }
        let dest = known.map(|id| {
            let mut dest = c.destination(id);
            dest.key = code.or(dest.key);
            if addr.starts_with("zv://") {
                if let Ok((_, Some(tag))) = network::vlan::split_invitation(addr) {
                    dest.relay = Some(tag);
                }
            }
            if c.settings.relay_only && dest.key.is_some() && c.settings.internet {
                dest.lan = None;
            }
            // Свой ретранслятор из приглашения либо из настроек — чтобы первый
            // набор шёл через достижимый узел, а не через публичный DNS/relay.
            dest.relay_url = network::vlan::relay_override(addr).or_else(|| {
                let relay = c.settings.relay_url.trim();
                (c.settings.internet && !relay.is_empty()).then(|| relay.to_owned())
            });
            // Прямые endpoint'ы из приглашения — для встречного dial без relay.
            dest.eps = network::vlan::endpoints_override(addr);
            dest
        });
        let sock = addr
            .parse::<SocketAddr>()
            .ok()
            .or_else(|| addr.parse().ok().map(|ip| SocketAddr::new(ip, 47778)))
            .filter(|a| a.port() != 0);
        (c.node.clone(), c.self_profile(), dest, sock)
    };
    let known = dest.as_ref().map(|d| d.id);
    let result = if let Some(mut target) = dest.clone() {
        if !node.is_connected(target.id) {
            core.lock()
                .toast("Подключаемся к виртуальной сети…", ToastKind::Info);
        }
        let needs_internet =
            target.key.is_some() && !node.overlay_enabled() && !node.is_connected(target.id);
        let first = if needs_internet && target.lan.is_none() {
            None
        } else {
            Some(node.connect_virtual(target.clone()).await)
        };
        match first {
            Some(Ok(id)) => Ok(id),
            Some(Err(e)) if !needs_internet => Err(e),
            _ => {
                if !enable_internet(core).await {
                    return;
                }
                // Даём узлу выйти в сеть до набора, иначе dial уйдёт раньше
                // публикации адреса и упрётся в таймаут.
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    node.overlay_online(),
                )
                .await;
                target.lan = None;
                node.connect_virtual(target).await
            }
        }
    } else if let Some(sock) = sock {
        let connected = node
            .peers
            .lock()
            .iter()
            .find(|(_, p)| p.addr == sock && p.media.is_none())
            .map(|(id, _)| *id);
        if let Some(id) = connected {
            Ok(id)
        } else {
            node.connect(sock).await
        }
    } else {
        Err(anyhow::anyhow!(
            "Укажите приглашение zv://, код zv1 или IP:порт"
        ))
    };
    match result {
        Ok(peer) if known.is_some_and(|id| peer != id) => {
            core.lock().toast("ID узла не совпадает", ToastKind::Error)
        }
        Ok(peer) => {
            let retry_dest = dest.clone();
            let request = |message: Request| {
                let node = node.clone();
                let dest2 = retry_dest.clone();
                async move {
                    // Межконтинентальный relay медленнее LAN — больший бюджет.
                    let timeout = std::time::Duration::from_secs(
                        if node.route(peer).is_some_and(|p| p.media.is_some()) { 20 } else { 8 },
                    );
                    let result = node.request(peer, message.clone(), timeout).await;
                    if result.is_err() {
                        // Повторяем идемпотентные Hello/заявку при любом таймауте,
                        // переподключаясь, если канал выпал.
                        if let Some(target) = dest2 {
                            if !node.is_connected(peer) {
                                node.connect_virtual(target).await?;
                            }
                            return node.request(peer, message, timeout).await;
                        }
                    }
                    result
                }
            };
            let result = async {
                let hello = request(Request::Hello {
                    relay: node.home_tag(),
                    protocol_version: common::PROTOCOL_VERSION,
                    app_version: common::APP_VERSION.into(),
                    profile,
                })
                .await;
                let ResponseBody::Hello {
                    relay,
                    profile,
                    protocol_version,
                } = hello?
                else {
                    anyhow::bail!("Нет ответа Hello")
                };
                anyhow::ensure!(
                    profile.user_id == peer && protocol_version == common::PROTOCOL_VERSION,
                    "Профиль или версия не совпадает"
                );
                let me = {
                    let mut c = core.lock();
                    c.host.remember_profile(&profile)?;
                    if let Some(sock) = sock {
                        c.addr_book.insert(peer, sock);
                    }
                    c.remember_relay(peer, relay.or_else(|| dest.and_then(|d| d.relay)));
                    c.remember_contact_key(peer);
                    if add {
                        c.host.outgoing_request(peer)?;
                    }
                    c.self_profile()
                };
                if add {
                    let ack = request(Request::FriendRequest { profile: me })
                        .await
                        .map_err(|e| anyhow::anyhow!("Нет подтверждения доставки заявки. {e}"))?;
                    anyhow::ensure!(
                        matches!(ack, ResponseBody::Accepted),
                        "Друг не подтвердил получение запроса"
                    );
                    Ok::<_, anyhow::Error>("Запрос дружбы доставлен".to_string())
                } else {
                    Ok(format!("Подключено: {}", profile.login))
                }
            }
            .await;
            let mut c = core.lock();
            match result {
                Ok(msg) => c.toast(msg, ToastKind::Info),
                Err(e) => c.toast(format!("Ошибка подключения: {e}"), ToastKind::Error),
            }
            c.repaint();
        }
        Err(e) => {
            let direct = core.lock().settings.direct;
            let mut c = core.lock();
            c.toast(format!("Не удалось подключиться: {e:#}"), ToastKind::Error);
            c.repaint();
            drop(c);
            // Прямой режим не пробил NAT (симметричный с обеих сторон) —
            // автоматически запускаем запасной обход (Tor), если друг не в сети.
            if direct {
                if let Some(id) = known {
                    if !node.is_connected(id) {
                        tokio::spawn(crate::bypass::auto_fallback(core.clone()));
                    }
                }
            }
        }
    }
}

async fn respond_to_invite(core: &Arc<Mutex<Core>>, chat_id: ChatId, token: String, accept: bool) {
    let (host_id, dest, node) = {
        let mut c = core.lock();
        let Some(host) = c
            .invites
            .iter()
            .find(|(info, key)| info.chat_id == chat_id && *key == token)
            .map(|(i, _)| i.host_user_id)
        else {
            return;
        };
        if !c.processing_invites.insert(chat_id) {
            return;
        }
        c.repaint();
        (host, c.destination(host), c.node.clone())
    };
    if !node.is_connected(host_id) {
        let _ = node.connect_virtual(dest).await;
    }
    let req = if accept {
        Request::AcceptInvite {
            chat_id,
            token: token.clone(),
        }
    } else {
        Request::DeclineInvite {
            chat_id,
            token: token.clone(),
        }
    };
    let res = node
        .request(host_id, req, std::time::Duration::from_secs(5))
        .await;
    let mut c = core.lock();
    c.processing_invites.remove(&chat_id);
    match res {
        Ok(ResponseBody::Chat(info))
            if accept
                && info.chat_id == chat_id
                && info.host_user_id == host_id
                && info
                    .members
                    .iter()
                    .any(|m| m.user_id == c.identity.user_id()) =>
        {
            let addr = c.peer_contact(host_id).unwrap_or_default();
            let v = c
                .chats
                .entry(chat_id)
                .or_insert_with(|| ChatView::new_ref(host_id, addr.clone()));
            v.info = Some(info);
            v.available = true;
            v.host = host_id;
            let _ = client_refs::upsert_ref(&c.storage, chat_id, host_id, &addr);
            c.open_tab(chat_id);
            c.invites
                .retain(|(i, key)| i.chat_id != chat_id || *key != token);
            c.persist_invites();
            drop(c);
            load_history_async(core, chat_id, None);
            tokio::spawn(async move {
                let _ = node
                    .request(
                        host_id,
                        Request::ChatInfo {
                            chat_id,
                            after_deletion: 0,
                        },
                        std::time::Duration::from_secs(5),
                    )
                    .await;
            });
            return;
        }
        Ok(ResponseBody::Accepted) if !accept => {
            c.invites
                .retain(|(i, key)| i.chat_id != chat_id || *key != token);
            c.persist_invites();
        }
        Ok(_) => c.toast(
            "Хост прислал неожиданный ответ на приглашение",
            ToastKind::Error,
        ),
        Err(e) => c.toast(
            format!("Не удалось обработать приглашение: {e:#}"),
            ToastKind::Error,
        ),
    }
    c.repaint();
}

fn search(core: &Arc<Mutex<Core>>, query: String) {
    let mut c = core.lock();
    c.search.generation += 1;
    let gen = c.search.generation;
    if !c.search.open || c.search.query != query {
        return;
    }
    c.search.hits.clear();
    c.search.unavailable.clear();
    c.search.searching = !query.trim().is_empty();
    if !c.search.searching {
        return;
    }
    let self_id = c.identity.user_id();
    // локальный поиск по своим чатам
    if let Ok(ResponseBody::Search { hits }) = c.host.search(self_id, &query, None) {
        c.search.hits.extend(hits);
    }
    // названия доступных чатов и логины друзей (без учёта регистра)
    let q = query.to_lowercase();
    if !q.trim().is_empty() {
        let mut extra = vec![];
        for (cid, v) in c.chats.iter() {
            if v.name().to_lowercase().contains(&q) {
                extra.push(SearchHit {
                    chat_id: *cid,
                    chat_name: v.name(),
                    message_id: MessageId(uuid::Uuid::nil()),
                    seq: 0,
                    author_login: String::new(),
                    snippet: "название чата".into(),
                    kind: HitKind::Chat,
                });
            }
        }
        c.search.hits.extend(extra);
    }
    let remotes: Vec<(UserId, ChatId, String)> = c
        .chats
        .iter()
        .filter(|(_, v)| v.host != self_id)
        .map(|(k, v)| (v.host, *k, v.name()))
        .collect();
    let node = c.node.clone();
    let core2 = core.clone();
    tokio::spawn(async move {
        for (host, cid, name) in remotes {
            let res = node
                .request(
                    host,
                    Request::Search {
                        query: query.clone(),
                        chat_id: Some(cid),
                    },
                    std::time::Duration::from_secs(3),
                )
                .await;
            let mut c = core2.lock();
            if c.search.generation != gen {
                return; // запоздалый ответ игнорируется
            }
            match res {
                Ok(ResponseBody::Search { hits }) => {
                    c.search.hits.extend(hits.into_iter().filter(|h| {
                        h.chat_id == cid && matches!(h.kind, HitKind::FileName | HitKind::Message)
                    }))
                }
                _ => c.search.unavailable.push(name),
            }
            c.repaint();
        }
        let mut c = core2.lock();
        if c.search.generation == gen {
            c.search.searching = false;
            c.repaint();
        }
    });
    c.repaint();
}

/// Перезапуск текущего exe от имени администратора (UAC): единственный способ
/// пробить UIPI и вводить ввод в окна с повышенными правами на этом ПК.
fn elevate_restart() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let args = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let exe_w: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let args_w: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(args_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as isize > 32
}
